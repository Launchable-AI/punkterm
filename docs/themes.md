# Themes

Code: `src/theme.rs` (palettes, themer loading), `src/ui.rs` (`cycle_theme`, `detect`), `src/sysmode.rs` (title bar).

## Choosing a theme

- **Ctrl+Shift+P** cycles themes with a crossfade; the choice is saved to punkterm's prefs.
- `punkterm --theme NAME` picks one for this run (not saved).

The cycle is punkterm's built-in palettes in order, then every dark theme in
`~/.config/themer/themes/*.toml` (read-only; light themer themes are skipped).

## Built-in palettes

| Name | Look |
|---|---|
| `neon` | default; magenta/cyan on near-black |
| `matrix` | green on black |
| `tron` | blue/cyan on navy-black |
| `green-black` | phosphor green on pure black |
| `blue-black` | electric blue on pure black |
| `amber` | amber CRT |
| `ghost` | monochrome white/gray |
| `burnt-orange-light` | light: warm cream and brown, burnt-orange accent (after the wezterm `burnt_orange_light` palette) |

A palette is a `Spec` in `theme.rs`. `surface` is the terminal background and
`bg` the window around it (a shade deeper than `surface`); `alert`/`busy`/`ready`
color session states and stay distinct from the accents.

## Title bar

The window's title bar follows the desktop's light/dark preference, not
punkterm's theme (`src/sysmode.rs`). On X11, GNOME draws it from the window's
`_GTK_THEME_VARIANT`, and a window that names none gets the GTK theme's
default, which for Ubuntu's Yaru is dark even in light mode. winit can't read
the preference there, so punkterm reads GNOME's
`org.gnome.desktop.interface color-scheme` at start (`prefer-dark` is dark;
`prefer-light` and `default` are light, unless the GTK theme is a `*-dark`
one) and follows changes with `gsettings monitor`, which exits with punkterm.
On Wayland, GNOME leaves the title bar to the app, and winit draws it
(Adwaita style) in the same light or dark. Without gsettings (not GNOME) the
title bar is left as it comes.

## Light/dark and Claude Code

Claude Code's `auto` theme only changes when the terminal sends a mode 2031
theme report (`ESC[?997;1n` dark, `ESC[?997;2n` light). punkterm sends one to
every pane it detects as a Claude session: once when the session is first
detected, and again whenever the theme crosses between light and dark.
A theme counts as light when its `surface` luminance is above 0.5
(`Theme::is_light`).

Panes not detected as Claude get nothing, so shells never see stray text.
The report is typed into the pane like input, so it goes to whatever has the
keyboard there: in the editor Claude opens with **Ctrl+G** it would be Esc,
then `n` (vim drops out of insert mode and repeats its last search). So a
session is told once, and told again on first detection only after it has
stopped looking like Claude for a minute (Claude quit and started again), not
each time the editor hides Claude's screen.

### Inside tmux

With tmux in between, Claude asks tmux, not punkterm, for the background and
theme, and tmux 3.6+ sends its own mode 2031 reports. Left alone, tmux decides
from whatever other clients it knows (or guesses dark) and overrides
punkterm's report, so long-running sessions would flip back.

So punkterm also tells tmux its colours (`Writer::report_colours` in
`src/tmuxcc.rs`), as a terminal answers OSC 10/11:

- on every pane listing (every 1.5 s, and at once after a theme change), each
  pane whose reported colours are stale gets
  `refresh-client -r '%N:ESC]10;rgb:…'` and `…]11;…` (cc-rail rails included);
- then one pane gets `set -p window-style default` followed by `set -pu
  window-style`. tmux re-sends theme reports to every pane whenever
  `window-style` changes; the pair leaves the options as they were.

tmux then derives each pane's light/dark from punkterm's background, answers
the pane's own colour queries with it, and reports it to Claude and cc-rail
itself. This is what kept sessions on the right theme regardless of which
machine you attach from: each punkterm reports its own theme on attach.

Caveats: the colours are per pane, so two punkterm instances attached to the
same session at once (e.g. desktop and laptop) take turns: the last to report
wins. tmux older than 3.4 rejects `-r` (punkterm ignores the error), and older
than 3.6 sends no theme reports, so there only the direct report above works.
