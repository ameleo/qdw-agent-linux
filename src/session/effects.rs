// SPDX-License-Identifier: GPL-3.0-only

//! The desktop effects that agents up to 0.7 turned off for remote
//! sessions (wallpaper, font smoothing, animations): they saved the user's
//! own settings in `$XDG_STATE_HOME/ameleo-display-agent/effects-saved`
//! before. Hosts no longer ask for that, so at its start the session agent
//! gives those settings back and removes the file.
//!
//! * GNOME: `gsettings` (`org.gnome.desktop.background picture-options`,
//!   `org.gnome.desktop.interface font-antialiasing` and
//!   `enable-animations`).
//! * Plasma: `kdeglobals` through `kwriteconfig6 --notify`
//!   (`AnimationDurationFactor`, `XftAntialias`), and the wallpaper plugin
//!   of each desktop through a Plasma script.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Desktop {
    Gnome,
    Plasma,
    Other,
}

fn desktop() -> Desktop {
    let current = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let has = |name: &str| current.split(':').any(|d| d.eq_ignore_ascii_case(name));
    if has("GNOME") {
        Desktop::Gnome
    } else if has("KDE") {
        Desktop::Plasma
    } else {
        Desktop::Other
    }
}

const WALLPAPER: &str = "wallpaper";
const FONT: &str = "font-smoothing";

fn saved_path() -> Option<PathBuf> {
    dirs::state_dir().map(|d| d.join("ameleo-display-agent").join("effects-saved"))
}

/// The user's own settings, saved while the effect is off.
fn load_saved() -> BTreeMap<String, String> {
    let Some(path) = saved_path() else {
        return BTreeMap::new();
    };
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

async fn output(cmd: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(cmd)
        .args(args)
        .output()
        .await
        .map_err(|e| format!("{cmd}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{cmd} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Gives back every setting saved by an earlier agent, then forgets them.
pub async fn restore_saved() {
    let saved = load_saved();
    if saved.is_empty() {
        return;
    }
    let desktop = desktop();
    for (key, value) in &saved {
        match restore(desktop, key, value).await {
            Ok(()) => tracing::info!(key, "desktop effect given back to the user"),
            Err(e) => tracing::warn!("cannot give back the {key} setting: {e}"),
        }
    }
    if let Some(path) = saved_path() {
        let _ = std::fs::remove_file(path);
    }
}

/// GNOME schema and key of an effect.
fn gsettings_key(key: &str) -> (&'static str, &'static str) {
    match key {
        WALLPAPER => ("org.gnome.desktop.background", "picture-options"),
        FONT => ("org.gnome.desktop.interface", "font-antialiasing"),
        _ => ("org.gnome.desktop.interface", "enable-animations"),
    }
}

/// `kdeglobals` group and key of an effect.
fn kdeglobals_key(key: &str) -> (&'static str, &'static str) {
    match key {
        FONT => ("General", "XftAntialias"),
        _ => ("KDE", "AnimationDurationFactor"),
    }
}

async fn restore(desktop: Desktop, key: &str, value: &str) -> Result<(), String> {
    match desktop {
        Desktop::Gnome => {
            let (schema, k) = gsettings_key(key);
            if value.is_empty() {
                output("gsettings", &["reset", schema, k]).await.map(drop)
            } else {
                output("gsettings", &["set", schema, k, value])
                    .await
                    .map(drop)
            }
        }
        Desktop::Plasma if key == WALLPAPER => plasma_script(&restore_wallpaper_script(value)?)
            .await
            .map(drop),
        Desktop::Plasma => {
            let (group, k) = kdeglobals_key(key);
            let mut args = vec![
                "--notify",
                "--file",
                "kdeglobals",
                "--group",
                group,
                "--key",
                k,
            ];
            if value.is_empty() {
                args.push("--delete");
            } else {
                args.push(value);
            }
            output("kwriteconfig6", &args).await.map(drop)
        }
        Desktop::Other => Ok(()),
    }
}

/// The script that gives each desktop its saved wallpaper plugin back.
fn restore_wallpaper_script(saved: &str) -> Result<String, String> {
    let safe = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    };
    let mut map = Vec::new();
    for pair in saved.split(';').filter(|p| !p.is_empty()) {
        let (id, plugin) = pair
            .split_once('=')
            .ok_or_else(|| format!("bad saved wallpaper {pair:?}"))?;
        if !id.chars().all(|c| c.is_ascii_digit()) || id.is_empty() || !safe(plugin) {
            return Err(format!("bad saved wallpaper {pair:?}"));
        }
        map.push(format!("{id}:'{plugin}'"));
    }
    Ok(format!(
        "var m={{{}}};desktops().forEach(function(d){{if(m[d.id])d.wallpaperPlugin=m[d.id]}})",
        map.join(",")
    ))
}

#[zbus::proxy(
    interface = "org.kde.PlasmaShell",
    default_service = "org.kde.plasmashell",
    default_path = "/PlasmaShell"
)]
trait PlasmaShell {
    fn evaluate_script(&self, script: &str) -> zbus::Result<String>;
}

/// Runs a Plasma script. Plasma may not be up yet at logon: retried.
async fn plasma_script(script: &str) -> Result<String, String> {
    let conn = zbus::Connection::session()
        .await
        .map_err(|e| e.to_string())?;
    let shell = PlasmaShellProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let mut last = String::new();
    for _ in 0..20 {
        match shell.evaluate_script(script).await {
            Ok(out) => return Ok(out.trim().to_string()),
            Err(e) => last = e.to_string(),
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    Err(format!("Plasma script failed: {last}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_script() {
        let s = restore_wallpaper_script("1=org.kde.image;7=org.kde.potd").unwrap();
        assert!(s.starts_with("var m={1:'org.kde.image',7:'org.kde.potd'};"));
        assert!(restore_wallpaper_script("1=a'b").is_err());
        assert!(restore_wallpaper_script("x=org.kde.image").is_err());
    }
}
