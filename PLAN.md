# PLAN: a polished plot viewer for R on Wayland

Working name: `diorite`.

This file briefs the coding agent. **MUST** marks a hard requirement. **SHOULD** marks a strong default: depart from it only with a written reason in `DECISIONS.md`.

## 1. Goal

Build a native Linux window for R plots that feels as good as `quartz` on macOS: crisp text, smooth resizing, no flicker, and almost no visible UI.

The user works in R through R.nvim (Neovim, tmux, Hyprland) and sometimes RStudio. They turn the viewer on with one line of R config. After that, `plot(x)` or printing a ggplot opens or updates the window, without stealing focus from the editor.

### Success looks like

1. With the opt-in line set, `plot(1:10)` opens the window. The next plot updates it.
2. Text and lines are sharp at 1x, 1.5x and 2x scaling.
3. Resizing feels continuous and ends in a correctly laid-out plot, not a stretched one.
4. Closing or crashing the viewer never harms the R session.
5. Removing the opt-in line restores R's original behaviour completely.

### Non-goals for v1

- Editing or annotating plots
- HTML widgets (plotly, leaflet) or `rgl` 3D plots
- macOS or Windows support
- Remote R (SSH, RStudio Server, containers)
- Embedding inside RStudio's Plots pane or a Neovim buffer
- Replacing file devices such as `png()`, `pdf()` or `ggsave()`

## 2. Architecture

```text
R session (R.nvim, RStudio, plain R)
  └─ R package `rplot`, Rust via extendr
       ├─ unigd: graphics device, plot history, redraw at a new size
       └─ background thread: socket client
                 │
                 │  Unix socket, versioned messages
                 ▼
Viewer process `rplot-viewer`, Rust
  ├─ session and history model
  ├─ render worker: SVG to pixels at physical resolution
  └─ GTK4 / libadwaita window on Wayland
```

### Decisions already made

| Area | Decision | Why |
|---|---|---|
| Processes | Viewer is separate from R | A viewer crash can't kill R, and the UI stays responsive while R is busy |
| Language | All project code in Rust, plus thin R wrappers | User requirement |
| R bindings | `extendr` | Maintained, and has a graphics device trait if we need our own device later |
| Graphics device | Build on the `unigd` C API | Already handles drawing callbacks, history and redraws |
| Plot format | SVG from `unigd` | Resolution independent, easy to inspect and test |
| UI | `gtk4-rs` with libadwaita | Native Wayland, fractional scaling, dark mode, good accessibility |
| SVG rendering | `resvg`, on a worker thread | Pure Rust. Confirm text quality in milestone 0 |

`unigd` is a C/C++ dependency. That is acceptable: the Rust requirement covers the code we write.

Put the plot source behind a Rust trait (`PlotSource`) and rendering behind another (`PlotRenderer`), so either can be replaced without touching the UI. Do not add other abstraction layers up front.

### Repository layout

```text
crates/protocol/   message types, framing, version handshake (no R, no GTK)
crates/viewer/     the GTK application
r-package/         R package; Rust code in src/rust
examples/          sample R plots used for visual tests
DECISIONS.md       choices made, with reasons
```

## 3. Opt-in and client support

The integration point is R's own `device` option, not any editor's API. This is what makes it work with any R client.

```r
# ~/.Rprofile
if (interactive() && requireNamespace("rplot", quietly = TRUE)) {
  options(device = rplot::rplot)
}
```

- Installing or loading the package **MUST NOT** change any option, hook or device. Only the user's config or an explicit `rplot::rplot()` call turns it on.
- The package **MUST NOT** edit the user's `.Rprofile` or editor config.
- There **MUST NOT** be code that depends on R.nvim. RStudio-specific code is allowed only where the device option isn't enough.
- If no Wayland display or viewer binary is found, give one clear warning and fall back to the device that would otherwise have been used. Never leave the user without plots.
- Scripts run with `Rscript`, and documents rendered with knitr or Quarto, **MUST** behave as if the package weren't installed.

### Client notes to verify

- **R.nvim in tmux**: a long-lived tmux server can hold an outdated `WAYLAND_DISPLAY`. Detect a failed connection and explain the fix.
- **RStudio**: it installs its own `RStudioGD` device and may override an option set in `.Rprofile`. Investigate setting ours from the `rstudio.sessionInit` hook, and document the tested setup.
- **RStudio**: resizing its panes can reactivate `RStudioGD` while another device is open. `httpgd` documents this problem. Show an "inactive device" state and don't fight for control.

## 4. Hard constraints

### R safety

- R is single-threaded. Only the main R thread may call the R API.
- Background threads may call only the `unigd` functions documented as thread-safe. Attach and get-device calls run on the main thread.
- Rendering at a new size needs R's main thread. Use the `unigd` `_wait` variants with a timeout, and treat `UNIGD_CALL_BUSY` as normal: keep the old frame and try again later.
- Rust panics **MUST NOT** cross into R or C. Catch them at every FFI boundary and return an R error or a safe default.
- An R error can `longjmp` past Rust destructors. Keep FFI functions small and use extendr's protection.
- Never block R while waiting for the viewer. Use a bounded queue, and drop superseded updates rather than waiting.
- Handle forks (`parallel::mclapply`): a child process **MUST NOT** use the parent's socket or threads. Compare the process ID before use.
- Check the `unigd` API revision at load, and fail with a useful message if it is too old.

### Protocol

- Use a Unix domain socket in a private directory under `$XDG_RUNTIME_DIR`, readable only by the user. No TCP port.
- Use length-prefixed messages with a maximum size. Reject malformed input without crashing.
- The first message exchanges protocol versions. A mismatch gives a readable error.
- Identify every plot by session ID, plot ID and revision. Discard results that arrive out of date.
- Minimum messages: `Hello`, `PlotChanged`, `PlotRemoved`, `RenderRequest`, `RenderResult`, `Busy`, `SessionClosed`.

### Viewer

- One viewer process serves all R sessions, with one window per session. Handle two sessions starting it at the same moment.
- The UI thread **MUST NOT** parse SVG, rasterize or wait on the socket.
- When an R session ends, keep its cached plots viewable at their last size until the window closes, and mark it as disconnected.
- Treat SVG as untrusted input: no external files, no network access.
- Collect no telemetry.

## 5. Look and feel

Quartz is the quality bar, not a design to copy. **The plot is the interface.**

### Window

- Show the plot edge to edge on its own background. No permanent toolbar, sidebar or status bar.
- Controls (previous, next, export, plot count) fade in on pointer movement and fade out when idle. Everything also works from the keyboard.
- Follow the system's light or dark theme for controls only. Never recolour the plot.
- On tiling compositors, look right with no title bar and at any size. Offer a setting to hide client-side decorations.
- Use a stable application ID in reverse-DNS form, so Hyprland rules can target it. Document an example rule.
- Do not request focus when a plot updates. Document a Hyprland rule for the first window, since focus is ultimately the compositor's decision.

### Rendering

- Rasterize at physical pixels, using the real fractional scale. Never upscale a 1x image as a final frame.
- Text **MUST** match the widths R used for layout. R-side measurement and viewer rendering need to resolve the same font files. Test long labels, legends, rotated text, `plotmath`, accented and CJK text, and emoji.
- Use the system sans-serif through fontconfig by default, and respect any font the plot specifies.
- Show only finished frames. Group bursts of drawing so users never see a half-drawn plot, but let animation loops update.

### Resizing

1. While dragging, scale the last frame immediately.
2. When the size settles, request a redraw from R.
3. Swap in the new frame with no blank frame between.
4. If R is busy, keep the scaled frame and show a subtle indicator after a short delay.

### Default keys

| Key | Action |
|---|---|
| `h` / `Left`, `l` / `Right` | Previous / next plot |
| `g` / `G` | First / newest plot |
| `y` | Copy as PNG |
| `s` | Save as PNG, SVG or PDF |
| `+` / `-` / `0` | Zoom in / out / reset |
| `d` | Delete plot from history (with undo) |
| `f` | Fullscreen |
| `q` | Close window |

If the user is viewing an older plot when a new one arrives, jump to the new one by default. Make this configurable.

### Configuration

Read an optional TOML file from `$XDG_CONFIG_HOME/rplot/config.toml`. The defaults must be good enough that most people never create it. Start with only: default size, decorations, follow newest plot, history limit, key bindings.

## 6. Performance targets

These are starting targets. Measure them in milestone 1 and record the hardware used.

| Measure | Target |
|---|---|
| Simple plot visible after R finishes drawing, viewer running | under 100 ms |
| First plot, including viewer start | under 500 ms |
| Scaled preview during resize | matches display refresh rate |
| Sharp redraw after resize settles, simple plot, R idle | under 200 ms |
| Scatterplot of 100,000 points | UI stays responsive; record render time |

## 7. Milestones

Finish and demonstrate each milestone before starting the next.

### 0. Prove the risky parts

Write small throwaway programs, not product code.

- Call the `unigd` C API from Rust inside an R package: attach, receive a change callback, and render SVG.
- Render ten sample plots with `resvg` and compare them with `ragg` or Cairo PNGs. Focus on text.
- Show a GTK4 window on Hyprland at 1x and 1.5x, and confirm pixel-sharp output.

**Done when** `DECISIONS.md` records a go or no-go for each, with screenshots. If `resvg` text isn't good enough, compare librsvg/Cairo. If `unigd` itself is the blocker, stop and ask the user before starting a custom device.

### 1. One plot, end to end

The device, socket and window work for the newest plot.

**Done when** base R and ggplot2 plots appear from plain R and R.nvim, killing the viewer leaves R working, and the next plot restarts it.

### 2. Resizing and history

**Done when** the four-step resize behaviour works, history navigation works, and resizing during `Sys.sleep(10)` neither freezes the window nor interrupts R.

### 3. Polish

Overlay controls, keys, copy, export, theming, configuration.

**Done when** the user has compared it side by side with `quartz` screenshots and approved it. This approval is theirs, not the agent's.

### 4. RStudio and robustness

**Done when** the RStudio setup is tested and documented, and multiple sessions, forks, and missing-display cases have tests.

### 5. Packaging

- Arch `PKGBUILD`, a release binary, and R package install instructions.
- Keep a CRAN release possible (vendored crates, offline build), but don't submit without asking.

### Later, only if measurements justify it

- A custom Rust graphics device through extendr, sending drawing commands instead of SVG.
- A GPU renderer such as `vello`.

## 8. Testing

- **Protocol**: round-trip, truncated, oversized and wrong-version messages.
- **R package**: open, plot, close; opt-in and opt-out; `Rscript` and knitr unaffected; `ggsave()` works while the viewer is open.
- **Visual**: compare the sample plots against approved images with a small tolerance and pinned fonts.
- **Failure**: kill the viewer mid-render, close the socket, fork R, exit R abruptly.
- **CI**: `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test`, `R CMD check`.

Automated tests can't judge smoothness or beauty. Provide a short manual checklist and a screen recording for each UI milestone.

## 9. Rules for the agent

1. Work on one milestone at a time, in small reviewable commits.
2. Read the current docs for `unigd`, `extendr`, `gtk4-rs` and `resvg` before using them. Don't rely on remembered APIs.
3. Every `unsafe` block needs a `// SAFETY:` comment. Keep `unsafe` out of the viewer and protocol crates.
4. No `unwrap()` or `expect()` on anything that can fail at runtime.
5. Justify each new dependency in one line in `DECISIONS.md`.
6. Never weaken or delete a test to make it pass.
7. Say plainly what you couldn't test, especially on a real Wayland display.
8. If a section 4 constraint conflicts with a feature, the constraint wins. Ask.

### Ask the user before

- Changing a decision in section 2
- Adding a permanent UI element
- Writing a custom graphics device
- Choosing a licence or publishing anything

## 10. Open questions

- Licence. Check `unigd`'s licence terms first, since the R package builds on it.
- Minimum R version. `unigd` 0.2.0 needs R 4.2 or later, so that is the floor.
- One window per session (current default), or one shared window with tabs?

## References

- [unigd C API](https://cran.r-project.org/web/packages/unigd/vignettes/c00_c_api.html)
- [httpgd](https://github.com/nx10/httpgd): prior art, also built on unigd
- [httpgd and RStudio](https://cran.r-project.org/web/packages/httpgd/vignettes/b02_rstudio.html): the device conflict
- [vellogd](https://github.com/yutannihilation/vellogd-r): prior art, a Rust and GPU graphics device
- [extendr graphics module](https://docs.rs/extendr-api/latest/extendr_api/graphics/)
