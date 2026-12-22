//! The desktop's light/dark preference, for the window's own decorations.
//!
//! On X11, GNOME draws the title bar from the window's `_GTK_THEME_VARIANT`
//! (winit's `set_theme`), and a window that names none gets the theme's
//! default, which for Ubuntu's Yaru is dark. winit can't read the desktop's
//! preference there, so punkterm reads GNOME's `color-scheme` itself and
//! follows it while it runs (`gsettings monitor`). On Wayland the same
//! `set_theme` picks the look of the title bar winit draws itself.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::Arc;

use winit::window::{Theme, Window};

const SCHEMA: &str = "org.gnome.desktop.interface";

/// A `color-scheme` value (as gsettings prints it) as a window theme. GNOME's
/// `default` is light; a `*-dark` GTK theme (older desktops, before
/// `color-scheme`) is dark.
fn theme_of(scheme: &str, gtk_theme: &str) -> Theme {
    let s = scheme.trim().trim_matches('\'');
    if s.ends_with("prefer-dark") {
        Theme::Dark
    } else if s.ends_with("prefer-light") {
        Theme::Light
    } else if gtk_theme.trim().trim_matches('\'').to_ascii_lowercase().ends_with("-dark") {
        Theme::Dark
    } else {
        Theme::Light
    }
}

fn get(key: &str) -> Option<String> {
    let out = Command::new("gsettings").args(["get", SCHEMA, key]).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Set the window's theme from the desktop's now, and again on each change.
/// Without gsettings (not GNOME), the window is left as it was.
pub fn follow(window: Arc<Window>) {
    let Some(scheme) = get("color-scheme") else { return };
    let gtk = get("gtk-theme").unwrap_or_default();
    window.set_theme(Some(theme_of(&scheme, &gtk)));
    std::thread::spawn(move || {
        // Through sh, holding its stdin: when punkterm exits, however it
        // exits, the pipe closes, `read` returns and the monitor is killed.
        let script = format!("gsettings monitor {SCHEMA} color-scheme & read _; kill $!");
        let spawned = Command::new("sh").args(["-c", &script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        let Ok(mut child) = spawned else { return };
        let (Some(_hold), Some(out)) = (child.stdin.take(), child.stdout.take()) else { return };
        // Lines are "color-scheme: 'prefer-dark'".
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let scheme = line.rsplit(':').next().unwrap_or_default();
            let gtk = get("gtk-theme").unwrap_or_default();
            window.set_theme(Some(theme_of(scheme, &gtk)));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemes() {
        assert_eq!(theme_of("'prefer-dark'\n", "'Yaru'"), Theme::Dark);
        assert_eq!(theme_of("'prefer-light'\n", "'Yaru-dark'"), Theme::Light);
        assert_eq!(theme_of("'default'\n", "'Yaru'"), Theme::Light);
        assert_eq!(theme_of("'default'\n", "'Adwaita-dark'"), Theme::Dark);
        assert_eq!(theme_of(" 'prefer-dark'", ""), Theme::Dark);
    }
}
