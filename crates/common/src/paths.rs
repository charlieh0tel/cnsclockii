//! Where private files are kept, outside every repository.

use std::env::{VarError, var_os};
use std::path::PathBuf;

/// `$XDG_CONFIG_HOME`, else `~/.config`; an error if neither it nor
/// `$HOME` is set.
pub fn config_home() -> Result<PathBuf, VarError> {
    match var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => Ok(PathBuf::from(dir)),
        _ => var_os("HOME").map(|home| PathBuf::from(home).join(".config")).ok_or(VarError::NotPresent),
    }
}
