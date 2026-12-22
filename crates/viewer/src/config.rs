//! Optional settings from `$XDG_CONFIG_HOME/rplot/config.toml`.
//!
//! Every key is optional and the defaults are meant to be right for most
//! people (PLAN.md §5). A missing file is normal; a broken one gives the
//! defaults plus one message on stderr.
//!
//! ```toml
//! default_size = [720, 576]   # first window, logical pixels
//! decorations = "client"      # or "none": no shadows, rounded corners
//! follow_newest = true        # jump to a new plot even when browsing older ones
//! history_limit = 50          # plots kept per session; 0 = no limit
//!
//! [keys]                      # GTK accelerator names; replaces the defaults
//! previous = ["h", "Left"]    # for the actions you list
//! ```
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub default_size: [u32; 2],
    pub decorations: Decorations,
    pub follow_newest: bool,
    pub history_limit: usize,
    pub keys: Keys,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            default_size: [720, 576],
            decorations: Decorations::Client,
            follow_newest: true,
            history_limit: 50,
            keys: Keys::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decorations {
    /// libadwaita's client-side decorations (shadow, rounded corners, resize
    /// borders). There is never a title bar either way.
    Client,
    /// None at all, for tiling compositors.
    None,
}

/// Key bindings per action, as GTK accelerator strings (`"h"`, `"Left"`,
/// `"<Shift>g"`, `"<Control>c"`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Keys {
    pub previous: Vec<String>,
    pub next: Vec<String>,
    pub first: Vec<String>,
    pub last: Vec<String>,
    pub copy: Vec<String>,
    pub save: Vec<String>,
    pub zoom_in: Vec<String>,
    pub zoom_out: Vec<String>,
    pub zoom_reset: Vec<String>,
    pub delete: Vec<String>,
    pub fullscreen: Vec<String>,
    pub close: Vec<String>,
}

fn v(keys: &[&str]) -> Vec<String> {
    keys.iter().map(|k| k.to_string()).collect()
}

impl Default for Keys {
    fn default() -> Self {
        // PLAN.md §5 "Default keys", plus the obvious synonyms.
        Keys {
            previous: v(&["h", "Left", "Page_Up"]),
            next: v(&["l", "Right", "Page_Down"]),
            first: v(&["g", "Home"]),
            last: v(&["<Shift>g", "End"]),
            copy: v(&["y", "<Control>c"]),
            save: v(&["s", "<Control>s"]),
            zoom_in: v(&[
                "plus",
                "<Shift>plus",
                "equal",
                "KP_Add",
                "<Control>plus",
                "<Control>equal",
            ]),
            zoom_out: v(&["minus", "KP_Subtract", "<Control>minus"]),
            zoom_reset: v(&["0", "KP_0", "<Control>0"]),
            delete: v(&["d", "Delete"]),
            fullscreen: v(&["f", "F11"]),
            close: v(&["q", "<Control>w"]),
        }
    }
}

impl Keys {
    /// (action name, accelerators) for every action.
    pub fn all(&self) -> [(&'static str, &[String]); 12] {
        [
            ("previous", &self.previous),
            ("next", &self.next),
            ("first", &self.first),
            ("last", &self.last),
            ("copy", &self.copy),
            ("save", &self.save),
            ("zoom-in", &self.zoom_in),
            ("zoom-out", &self.zoom_out),
            ("zoom-reset", &self.zoom_reset),
            ("delete", &self.delete),
            ("fullscreen", &self.fullscreen),
            ("close", &self.close),
        ]
    }
}

/// `$XDG_CONFIG_HOME/rplot/config.toml`, or `~/.config/rplot/config.toml`.
pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("rplot").join("config.toml"))
}

/// Parses a config file's text.
pub fn parse(text: &str) -> Result<Config, String> {
    let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
    if c.default_size.iter().any(|&n| !(100..=10000).contains(&n)) {
        return Err(format!(
            "default_size {:?} is out of range (100 to 10000)",
            c.default_size
        ));
    }
    Ok(c)
}

/// Loads the config. Returns the defaults and a message if the file exists
/// but can't be used; a missing file is not an error.
pub fn load_from(path: &Path) -> (Config, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(text) => match parse(&text) {
            Ok(c) => (c, None),
            Err(e) => (
                Config::default(),
                Some(format!("{}: {e}; using the defaults", path.display())),
            ),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), None),
        Err(e) => (
            Config::default(),
            Some(format!("{}: {e}; using the defaults", path.display())),
        ),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(parse("").unwrap(), Config::default());
    }

    #[test]
    fn partial_settings_keep_other_defaults() {
        let c = parse("follow_newest = false\n[keys]\nprevious = [\"k\"]\n").unwrap();
        assert!(!c.follow_newest);
        assert_eq!(c.keys.previous, vec!["k".to_string()]);
        assert_eq!(c.keys.next, Keys::default().next);
        assert_eq!(c.history_limit, 50);
        assert_eq!(c.decorations, Decorations::Client);
    }

    #[test]
    fn every_setting_parses() {
        let c = parse(
            "default_size = [800, 600]\ndecorations = \"none\"\nfollow_newest = false\nhistory_limit = 0\n",
        )
        .unwrap();
        assert_eq!(c.default_size, [800, 600]);
        assert_eq!(c.decorations, Decorations::None);
        assert_eq!(c.history_limit, 0);
    }

    #[test]
    fn mistakes_are_reported_not_ignored() {
        assert!(parse("decorations = \"fancy\"").is_err());
        assert!(parse("follow_newst = true").is_err()); // typo
        assert!(parse("default_size = [10, 10]").is_err());
        assert!(parse("[keys]\nprevius = [\"k\"]").is_err());
        assert!(parse("not toml").is_err());
    }

    #[test]
    fn missing_file_is_silent_broken_file_is_not() {
        let dir = std::env::temp_dir().join(format!("rplot-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (c, msg) = load_from(&dir.join("nope.toml"));
        assert_eq!(c, Config::default());
        assert!(msg.is_none());
        let bad = dir.join("bad.toml");
        std::fs::write(&bad, "history_limit = \"many\"").unwrap();
        let (c, msg) = load_from(&bad);
        assert_eq!(c, Config::default());
        assert!(msg.is_some_and(|m| m.contains("bad.toml")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
