//! Datorn: the panel's own preferences. What it does to the computer itself — the login entry and
//! keeping it awake — is behind [`crate::platform`].

use std::path::{Path, PathBuf};

use crate::platform;

/// `$XDG_CONFIG_HOME/mio-control/installningar`, or `%APPDATA%\mio-control\installningar`.
pub fn preferences_path() -> Option<PathBuf> {
    platform::preferences_path()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    /// Hold sleep off for as long as the panel runs.
    pub keep_awake: bool,
    /// Show the tray icon. Without it the window opens at start and closing it quits the panel.
    pub tray: bool,
    /// The credit meter's monthly limit in cents. The panel's own; never sent to the gateway.
    pub credit_limit_cents: u64,
}

impl Default for Preferences {
    fn default() -> Self {
        Self { keep_awake: false, tray: true, credit_limit_cents: crate::credit::DEFAULT_LIMIT_CENTS }
    }
}

impl Preferences {
    /// `håll-vaken=ja|nej`, `systemfält=ja|nej` and `kreditgräns=<dollar>`, one per line;
    /// anything else keeps the default.
    pub fn parse(text: &str) -> Self {
        let mut preferences = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            if key.trim() == "kreditgräns" {
                if let Some(cents) = crate::credit::parse_limit(value) {
                    preferences.credit_limit_cents = cents;
                }
                continue;
            }
            let on = match value.trim() {
                "ja" => true,
                "nej" => false,
                _ => continue,
            };
            match key.trim() {
                "håll-vaken" => preferences.keep_awake = on,
                "systemfält" => preferences.tray = on,
                _ => {}
            }
        }
        preferences
    }

    pub fn to_text(self) -> String {
        let word = |on: bool| if on { "ja" } else { "nej" };
        format!(
            "håll-vaken={}\nsystemfält={}\nkreditgräns={}\n",
            word(self.keep_awake),
            word(self.tray),
            crate::credit::format_limit(self.credit_limit_cents)
        )
    }

    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    pub fn save(self, path: &Path) -> Result<(), String> {
        let fail = |_| "Kunde inte spara panelens inställningar.".to_owned();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(fail)?;
        }
        std::fs::write(path, self.to_text()).map_err(fail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_and_tolerate_noise() {
        assert_eq!(Preferences::parse(""), Preferences { keep_awake: false, tray: true, credit_limit_cents: 2_000 });
        let preferences = Preferences { keep_awake: true, tray: false, credit_limit_cents: 1_550 };
        assert_eq!(Preferences::parse(&preferences.to_text()), preferences);
        assert!(preferences.to_text().contains("kreditgräns=15,50\n"));
        assert_eq!(
            Preferences::parse("håll-vaken=kanske\nannat=ja\nsystemfält = nej\nkreditgräns=gratis\n"),
            Preferences { keep_awake: false, tray: false, credit_limit_cents: 2_000 }
        );
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mio-control/installningar");
        preferences.save(&path).unwrap();
        assert_eq!(Preferences::load(&path), preferences);
    }
}
