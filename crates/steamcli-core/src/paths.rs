//! Where steamcli keeps its files (XDG base directories).
//!
//! - config (`credentials.json` when no keyring is available):
//!   `$STEAMCLI_CONFIG_DIR`, else `$XDG_CONFIG_HOME/steamcli`, else `~/.config/steamcli`
//! - data (the default game library): `$STEAMCLI_DATA_DIR`, else
//!   `$XDG_DATA_HOME/steamcli`, else `~/.local/share/steamcli`

use crate::{Error, Result};
use std::path::PathBuf;

const APP: &str = "steamcli";

pub fn config_dir() -> Result<PathBuf> {
    resolve(&env, "STEAMCLI_CONFIG_DIR", "XDG_CONFIG_HOME", ".config")
}

pub fn data_dir() -> Result<PathBuf> {
    resolve(&env, "STEAMCLI_DATA_DIR", "XDG_DATA_HOME", ".local/share")
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Pure resolution so tests don't touch the process environment. Relative
/// paths in the XDG variables are ignored, as the spec requires.
fn resolve(
    env: &dyn Fn(&str) -> Option<String>,
    override_var: &str,
    xdg_var: &str,
    home_suffix: &str,
) -> Result<PathBuf> {
    let absolute = |v: Option<String>| v.map(PathBuf::from).filter(|p| p.is_absolute());
    if let Some(dir) = absolute(env(override_var)) {
        return Ok(dir);
    }
    if let Some(base) = absolute(env(xdg_var)) {
        return Ok(base.join(APP));
    }
    absolute(env("HOME"))
        .map(|home| home.join(home_suffix).join(APP))
        .ok_or(Error::NoHome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    fn config(vars: &'static [(&'static str, &'static str)]) -> Result<PathBuf> {
        resolve(
            &with(vars),
            "STEAMCLI_CONFIG_DIR",
            "XDG_CONFIG_HOME",
            ".config",
        )
    }

    #[test]
    fn override_wins_over_xdg_and_home() {
        let dir = config(&[
            ("STEAMCLI_CONFIG_DIR", "/custom"),
            ("XDG_CONFIG_HOME", "/xdg"),
            ("HOME", "/home/u"),
        ]);
        assert_eq!(dir.unwrap(), PathBuf::from("/custom"));
    }

    #[test]
    fn xdg_then_home() {
        let xdg = config(&[("XDG_CONFIG_HOME", "/xdg"), ("HOME", "/home/u")]);
        assert_eq!(xdg.unwrap(), PathBuf::from("/xdg/steamcli"));
        let home = config(&[("HOME", "/home/u")]);
        assert_eq!(home.unwrap(), PathBuf::from("/home/u/.config/steamcli"));
    }

    #[test]
    fn relative_values_are_ignored() {
        let dir = config(&[("XDG_CONFIG_HOME", "rel"), ("HOME", "/home/u")]);
        assert_eq!(dir.unwrap(), PathBuf::from("/home/u/.config/steamcli"));
        assert!(matches!(config(&[("HOME", "rel")]), Err(Error::NoHome)));
        assert!(matches!(config(&[]), Err(Error::NoHome)));
    }

    #[test]
    fn data_dir_uses_its_own_variables() {
        let dir = resolve(
            &with(&[("HOME", "/home/u")]),
            "STEAMCLI_DATA_DIR",
            "XDG_DATA_HOME",
            ".local/share",
        );
        assert_eq!(dir.unwrap(), PathBuf::from("/home/u/.local/share/steamcli"));
    }
}
