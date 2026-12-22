# rplot (working name: diorite)

A plot window for R on Linux/Wayland that aims to feel like `quartz` on macOS:
sharp text at any scale, smooth resizing, no flicker and almost no visible UI.

R draws with [unigd](https://github.com/nx10/unigd); a separate program,
`rplot-viewer` (GTK4/libadwaita), shows the plots. If the viewer crashes or is
closed, R carries on; the next plot starts it again.

## Turn it on

Add this to `~/.Rprofile`:

```r
if (interactive() && requireNamespace("rplot", quietly = TRUE)) {
  options(device = rplot::rplot)
}
```

Loading the package changes nothing; only this line does. Remove it and R
behaves exactly as before. In `Rscript`, knitr and Quarto, or without a Wayland
display, rplot steps aside and R uses its usual device.

If `rplot-viewer` is not on your `PATH`, tell rplot where it is:

```r
options(rplot.viewer = "~/path/to/rplot-viewer")
```

`rplot::rplot_status()` shows whether each rplot device is connected.

## Building (development)

```sh
cargo build --release -p rplot-viewer      # target/release/rplot-viewer
R CMD INSTALL r-package                    # the R package (needs cargo)
```

Requirements: R ≥ 4.2 with unigd ≥ 1.0.0, Rust ≥ 1.89, GTK ≥ 4.16,
libadwaita ≥ 1.6.

## Using the window

Move the pointer over the window to show the controls (previous, plot count,
next, and a menu for copy, save, zoom and delete). They fade out after 1.5 s.
Everything also works from the keyboard:

| Key | Action |
|---|---|
| `h` / `←` / `PgUp`, `l` / `→` / `PgDn` | Previous / next plot |
| `g` / `Home`, `G` / `End` | First / newest plot |
| `y` / `Ctrl+C` | Copy as PNG |
| `s` / `Ctrl+S` | Save as PNG, SVG or PDF (by file extension) |
| `+` / `-` / `0` | Zoom in / out / reset (text and symbols; R redraws the plot) |
| `d` / `Delete` | Delete the plot from the history (Undo for 5 s) |
| `f` / `F11` | Fullscreen |
| `q` / `Ctrl+W` | Close the window |

PNG is what you see, at your screen's resolution. SVG is the plot as R drew
it. PDF comes from R (unigd's Cairo renderer), so it needs the R session to
still be running.

## Configuration

Optional: `~/.config/rplot/config.toml` (or under `$XDG_CONFIG_HOME`). Every
setting has a default; list only what you want to change.

```toml
default_size = [720, 576]   # first window, logical pixels
decorations = "client"      # "none": no shadow, rounded corners or resize border
follow_newest = true        # jump to a new plot even while browsing older ones
history_limit = 50          # plots kept per R session; 0 = no limit

[keys]                      # GTK accelerator names, e.g. "k", "Up", "<Control>p".
previous = ["k", "Left"]    # An action you list here loses its default keys.
next = ["j", "Right"]
```

Actions: `previous`, `next`, `first`, `last`, `copy`, `save`, `zoom_in`,
`zoom_out`, `zoom_reset`, `delete`, `fullscreen`, `close`. A mistake in the
file gives the defaults and one message on the viewer's stderr.

## Hyprland

The window's class (Wayland app ID) is `io.github.diorite.RPlot`.

A new window normally takes the keyboard focus. That is the compositor's
decision, so to keep typing in your editor when the first plot appears, add a
rule. With Hyprland's Lua configuration (0.57 and later):

```lua
hl.window_rule({
  name = "rplot",
  no_initial_focus = true,
  match = { class = "^(io\\.github\\.diorite\\.RPlot)$" },
})
```

Add `float = true` and `size = {720, 576}` if you prefer the plot window
floating. Later plots never ask for focus either way. If you tile, consider
`decorations = "none"` in the config.

### tmux

R inside tmux sees the environment tmux was started with. If `WAYLAND_DISPLAY`
there is out of date, rplot says so and falls back to R's usual device. Fix it
with `tmux set-environment -g WAYLAND_DISPLAY "$WAYLAND_DISPLAY"` from a fresh
terminal, or add `WAYLAND_DISPLAY` to tmux's `update-environment` option.

## Status

Milestones 0–3 of `PLAN.md` are done; RStudio support (milestone 4) and
packaging (milestone 5) are not. Decisions, measurements and known gaps are in
`DECISIONS.md`. Licence: not chosen yet.
