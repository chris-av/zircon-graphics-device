# Manual checklist

Automated tests can't judge feel or looks (PLAN.md §8). Before accepting a UI
milestone, go through this list on a real display with a real mouse.

Setup: `R CMD INSTALL r-package`, `cargo build --release -p rplot-viewer`,
and the `.Rprofile` lines from the README. Start R from R.nvim or a terminal.

## Plots appear (milestone 1)

- [ ] `plot(1:10)` opens the window; your editor keeps the focus (with the
      Hyprland rule from the README).
- [ ] A ggplot appears whole, with no blank page or half-drawn frame first.
- [ ] Text is sharp at your scale (1x; and 1.5x or 2x if you have them).
- [ ] `pkill rplot-viewer`, then `plot(2)`: R is fine and the window returns.

## Resizing and history (milestone 2)

- [ ] Drag a window edge: the plot follows at once (scaled) and is redrawn
      sharp, correctly laid out, within about 0.2 s of stopping.
- [ ] Resize during `Sys.sleep(10)`: no freeze, and the sleep isn't cut short.
- [ ] Resize during `t0 <- Sys.time(); while (Sys.time() - t0 < 5) NULL`:
      "Waiting for R…" appears, then the sharp plot when R is free.
- [ ] `h` / `l` step through earlier plots; each is redrawn at the window size.

## Polish (milestone 3)

- [ ] Moving the mouse shows the controls; they fade after 1.5 s still, stay
      while hovered or while the menu is open, and hide when the mouse leaves.
- [ ] The controls follow your light/dark theme; the plot keeps its colours.
- [ ] `y` (or the menu) copies the plot; paste it into another app.
- [ ] `s` saves: try `.png`, `.svg` and `.pdf`, and open each file.
- [ ] `+` / `-` / `0` change the zoom; text gets bigger but the plot still
      fills the window.
- [ ] `d` deletes with an Undo toast; Undo brings the plot back; without Undo
      it is gone for good (also from `unigd::ugd_id()` in R).
- [ ] `f` toggles fullscreen; `q` closes; the next plot reopens the window.
- [ ] A `config.toml` with `decorations = "none"` and a rebound key works.
- [ ] Side by side with quartz screenshots: does it feel and look as good?
