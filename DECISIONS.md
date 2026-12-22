# DECISIONS

Choices made, with reasons. See PLAN.md for the brief.

## Decisions

### D1. unigd C API facts (read from unigd 1.0.0, 2026-12-21)

PLAN.md was written against unigd 0.2.0. CRAN now ships **unigd 1.0.0**, which provides **API v1 revision 2**. The facts below were read from the installed `include/unigd_api_v1.h` and the `c00_c_api` vignette:

- Get the vtable with `R_GetCCallable("unigd", "api_v1_create")`. Revision 1 added the `_wait` calls and revision 2 added `device_plot_stats`. Members are only ever appended. The revision is parsed from `info()` (`"unigd <version>"`): revision 1 needs version ≥ 0.2.0.9002 and revision 2 needs ≥ 0.2.0.9005.
- **Thread rules:** `device_attach` and `device_get` must run on R's main thread. Every other call is thread-safe, never raises an R error, and reports failure through NULL or false. `state_change` runs on R's main thread.
- **`device_render_create_wait(..., wait_ms, &status)`** returns `UNIGD_CALL_OK`, `UNIGD_CALL_FAILED` or `UNIGD_CALL_BUSY`.
  - On BUSY (with `wait_ms > 0`) it still returns the last complete stored page at its stored size, and unigd sends a `state_change` once R runs tasks again.
  - A plot R is still drawing renders at its stored size with status OK, followed by a `state_change` when R finishes drawing.
- Once the device starts closing, every pending call returns at once, so the `close` callback can join threads.
- `devnum` is the R-level device number (`dev.cur()`), the same as httpgd uses.
- **Policy:** require revision ≥ 2 and fail at load with a message naming the installed unigd version. The floor is unigd ≥ 1.0.0.

### D2. unigd API bound by hand-written `#[repr(C)]` structs, no C shim, no bindgen

The header is small (21 function pointers) and only ever appended to, so mirroring it by hand keeps all project code in Rust and avoids a libclang build dependency. The required revision is checked at load, so the field order is the only risk. The 0a spike exercised render, wait, attach, state and destroy end to end through these structs.

### D3. Milestone 0a, unigd from Rust inside an R package: **GO**

Spike: `spikes/unigdrs/` (extendr 0.9). Log: `docs/m0/unigd-spike-log.txt`.

- Attach works, and `state_change` fires on the main thread. It fires **once per drawing operation**: one ggplot gave 18 callbacks in about 23 ms. The callback must therefore only set a flag and wake the worker, and the worker must debounce.
- A background-thread render with `_wait` (200 ms) **while R runs `Sys.sleep()`** finished in about 2 ms with status OK at the new size. R's event loop runs unigd's queued main-thread task.
- A background render **during a busy loop** returned BUSY after 200 ms with the old frame at its stored size. A `state_change` arrived as soon as R was free, which serves as the retry signal.
- Rendering a 1000×700 SVG takes 2 ms for a base plot and 35 ms for a ggplot. A main-thread render takes 70 ms (ggplot replay).
- `dev.off()` → `close` callback → the worker thread was joined, `device_destroy` was called, and R carried on.
- The SVG uses resolved font names (`font-family: Noto Sans, sans-serif`) and puts R's measured width on every string (`textLength` with `lengthAdjust="spacingAndGlyphs"`). That attribute is what keeps the viewer faithful to R's layout.
- **Finished frames:** a render while R is mid-drawing returns OK at the stored size, which could show a partial plot. Milestone 1 will debounce state changes. It will also treat a render whose returned size doesn't match the requested size as provisional, and wait for the follow-up `state_change` before showing it.

### D4. Milestone 0b, resvg text quality: **GO**, with one caveat (emoji)

Spike: `spikes/render-compare/`, using resvg/usvg 0.51. Samples come from `examples/make_samples.R`. Evidence: `docs/m0/*-zoom.png`, `*.compare-ragg.png` (left: ragg, middle: resvg, right: difference).

- usvg 0.51 takes a pluggable `FontResolver` trait. The spike used `FontdbResolver` with the generic families mapped through `fc-match`, which gives Noto Sans, the same font R and systemfonts picked.
- Latin, accented, rotated, plotmath, legend and facet text: same font, same positions, same widths as ragg. Pixels differing by more than 64 levels: 0.3–1.3% against ragg and 0.1–0.5% against unigd's Cairo PNG, all on antialiased edges. At 2x the text is visibly sharper than ragg at 1x, as expected.
- **Timings** (Intel i5-10310U, 8 threads, release build):

  | Plot | Parse | Render 1x | Render 2x |
  |---|---|---|---|
  | Typical | 1–2 ms | 8–26 ms | 25–86 ms |
  | 100k-point scatter (4.9 MB SVG) | 279 ms | 126 ms | 167 ms |

  The fontdb system-font scan takes 50–290 ms, cold or warm. Parsed trees and the font database therefore belong on the worker thread and should be cached.
- **CJK: pass**, after installing `noto-fonts-cjk`. resvg falls back to Noto Sans CJK, and the title and axis labels sit at the same positions and widths as ragg (`docs/m0/cjk-title-zoom.png`). In the bold title resvg picks a bold CJK face, while ragg uses a light one. Pixels differing: 0.53% against ragg. Without a CJK font, every renderer draws boxes, so README should list a CJK font as a recommended package.
- **Caveat, emoji widths come from unigd, not resvg.** The installed emoji font is Apple Color Emoji. unigd's measured `textLength` for strings that contain emoji is too small: 86.7 px for the bold title "Emoji: 📈 🚀 ✅ 🐍". resvg honours `textLength` and squeezes the whole string, ragg draws the natural width, and unigd's own Cairo PNG shows a box for ✅. This is a metric mismatch on R's side. Milestone 1 option: when a string's natural width deviates by more than about 15% from `textLength` and the string needs fallback fonts, drop `textLength` and draw at natural width around the same anchor, which is what ragg effectively does. To be decided in milestone 1. If needed, report the issue upstream to unigd.
- librsvg/Cairo comparison: not needed, since resvg met the bar for every testable script.

### D5. Milestone 0c, GTK4 sharpness on Hyprland: **GO** at 1x, 1.25x, 1.5x, 1.75x and 2x

Spike: `spikes/gtk-sharp/`, using gtk4-rs 0.11 (feature `v4_16`) and libadwaita 0.9, on GTK 4.24.2 and Hyprland 0.57.2.

- A custom widget builds a `gdk::MemoryTexture` sized `round(logical × surface.scale())`. A `grim` capture of the window is checked pixel by pixel against a 1-pixel checkerboard with a red 10-pixel grid.
- **The GTK pipeline does fractional scaling correctly** (`WAYLAND_DEBUG`). It receives `wp_fractional_scale_v1.preferred_scale(180)`, which is 1.5. It attaches a 1902×1017 buffer with `wp_viewport.set_destination(1268, 678)`, exactly 1.5×.
- **Trap found and fixed:** drawing the texture with `append_scaled_texture(.., ScalingFilter::Nearest, logical_rect)` (a GSK texture-scale node) is **not** pixel-exact at scale > 1. GSK renders that node at logical resolution and then scales it up.
  - Before the fix: 2x showed 2×2 pixel blocks and 1.5x showed a grey moiré, with only 7% exact pixels (`docs/m0/gtk-sharp-1.5x-before-fix.png`).
  - An offscreen render through the window's own `GskVulkanRenderer` reproduced it, so GTK causes it, not Hyprland. All of GSK's renderers behaved the same.
- **Rule for the viewer:** in `snapshot`, call `snapshot.scale(1/s, 1/s)` and then draw a plain `append_texture(tex, device_rect)` at the texture's exact pixel size. Results with this rule:
  - On screen at 1.25x, 1.5x, 1.75x and 2x (headless test output): 100% exact pixels, every checker pair alternating, 0 broken.
  - At 1x on eDP-1: 100% exact.
  - At 1.5x on the real eDP-1 panel: only the broken path was captured there, but the same compositor path is verified on the headless output.
  - Screenshots: `docs/m0/gtk-sharp-1x.png`, `gtk-sharp-1.5x.png`.
- **Hyprland 0.57 uses a Lua config:** `hyprctl keyword` returns "unknown request". The commands that work are:
  - Set a monitor scale: `hyprctl eval 'hl.monitor({ output = "...", scale = 1.5, ... })'`.
  - Test without touching real displays: `hyprctl output create headless NAME`.
  - Window rules are written as `hl.window_rule({...})`. The README's Hyprland examples must use this Lua syntax, with the older `windowrule` syntax as a secondary example.

### D6. Rectangular clips are drawn without resvg's clip machinery (milestone 1)

Every unigd SVG wraps the whole plot in `<g clip-path>`: one clip covering the canvas and one per panel. resvg handles any clip by rendering the group into a full-canvas layer and multiplying by a full-canvas mask. A 948x1038 ggplot took 49 ms to rasterize, against 7 ms with the clips removed. R only clips to axis-aligned rectangles, so `render::draw_group` walks the tree itself:
- A clip that covers the canvas is skipped.
- A smaller rectangular clip draws its group into a layer the size of the rectangle, and scales the border pixels by their exact coverage, which is what an antialiased mask gives.
- Anything else (masks, filters, opacity, non-rectangular clips, rotation) goes to `resvg::render_node` unchanged.

usvg gives horizontal and vertical lines no layer box, so `render_node` cannot draw them; `draw_group` strokes those itself (solid colour only, which is all R produces). The bug this caught was boxplot medians going missing.

`crates/viewer/tests/fast_clip.rs` compares the result to `resvg::render` for the nine samples in `examples/svg/` at 1x, 1.5x and 2x. It requires fewer than 0.5% of pixels to differ by more than 16/255.
- Seven samples match exactly at every scale.
- `lines` differs by 0.04–0.07% and `plotmath` by under 0.01%.
- `rotated_text` differs by 0.27–0.35%.
- `facets` differs by 0.17% at 1.5x and 0.08% at 2x. The difference is a one-pixel column at a panel edge that falls on a half-pixel; both renders are plausible.

Rasterizing gets 2.5–6x faster (for example, ggplot_legend at 2x went from 81 ms to 18 ms). The 100k-point scatter is still about 400 ms in the viewer, because parsing and drawing 100k paths dominate; see Measurements.

### D7. Viewer state and render requests (milestone 1)

- **Tree cache key:** the cache key is the SVG `Arc<str>` itself (pointer equality), not (session, plot, rev). A re-render at a new size keeps the same rev, so keying by rev showed the old size forever.
- **Sessions:** sessions are keyed by the R session's random `session_id`, with a separate connection → session map. After the viewer is killed and restarted, or the socket drops, R reconnects into the same window.
- **Window size for new sessions:** `HelloAck` sends the size of the most recently resized window (default 720x576), so R draws the first plot at the size it will be shown.
- **Request loops:** `last_asked` guards against loops. The viewer asks for a plot at a given size at most once until a new `PlotChanged` arrives for that plot, so a session that answers at another size cannot loop.
- **Settle time:** the viewer asks R to redraw 75 ms after the last size change. It started at 120 ms, which missed the 200 ms resize target (see Measurements). Until then the old raster is shown aspect-fit.

### D8. R client timing (milestone 1)

- **Debounce:** `state_change` fires once per drawing operation. The worker waits for 20 ms with no further change. In milestone 3 this became the first step of D11; the 200 ms cap became the 500 ms fallback there.
- **Busy R:** the client renders with `wait_ms = 100`. If R is busy, the viewer gets `Busy` and the request is retried every 300 ms; unigd also sends `state_change` once R is free.
- **Partial frames:** if R paused for more than 20 ms in the middle of a plot (ggplot computes after `grid.newpage`), the viewer briefly showed the partial plot, usually a blank page. Superseded in milestone 3 by D11, which sends a frame only once R is idle.
- **Reconnects:** after the viewer dies, the next plot reconnects or respawns it from the worker thread, never from R's thread. Reconnect attempts are at least 5 s apart, so a missing viewer costs nothing per plot.

### D9. Fake viewer for R tests

`crates/protocol/examples/fake_viewer.rs` binds the socket, answers `Hello`, can request a plot at another size, can exit after N messages, and logs every message to a file. `r-package/tests/testthat/test-device.R` starts it with a private `XDG_RUNTIME_DIR` and runs R in child processes, so the tests need no display and never start the real viewer.

The tests cover:
- Loading the package changes nothing.
- A plot arrives at the window size.
- A resize request gets a `RenderResult`.
- `Rscript` and knitr never contact the viewer.
- No viewer: exactly one warning, then pdf.
- A viewer dying mid-session leaves R working.
- `mclapply` children never connect (one `Hello` only) and the parent keeps working.

Build the fake viewer with `cargo build -p rplot-protocol --example fake_viewer` before running the tests. Otherwise the tests are skipped.

### D10. Resizing and history (milestone 2)

**Resize, in four steps:**
1. While the size changes, the old frame is shown scaled to fit.
2. 75 ms after the last change, the viewer asks R for the new size.
3. The sharp frame replaces the old one in a single draw.
4. If no answer has come 300 ms after the request, a "Waiting for R…" pill appears in the bottom-right corner. It hides as soon as the answer arrives or the session disconnects.

The pill is the only transient control so far. It was part of the approved plan (four-step resize), so it is not a new permanent UI element.

**History:**
- `h`/Left/PageUp and `l`/Right/PageDown step through the plots; `g`/Home and `G`/End jump to the first and last.
- The other keys stay in milestone 3. Navigation needs at least these to be usable.
- A plot whose SVG is cached shows at once, scaled, while R redraws it at the window size.
- A new plot always becomes the shown plot, as in quartz. The `follow_newest` setting is milestone 3.

**Removal:**
- When R removes the plot being shown (`ugd_remove`, `ugd_clear`), the viewer shows the next plot, else the previous one, else nothing.
- Removing plots from the viewer (`d` with undo) is milestone 3.

**No duplicate frames:** before, the newest plot was sent twice when R answered a viewer request for it: once as `RenderResult` and again as `PlotChanged`. Now:
- After answering a request for the newest plot, the R client records it as sent.
- A sync skips a frame that a pending request will answer.
- The viewer also ignores an SVG identical to the one it has.

The R test "a request while R computes" checks this.

**Isolated test viewer:** `RPLOT_VIEWER_ISOLATED=1` turns off the D-Bus single-instance check. A test viewer with its own `XDG_RUNTIME_DIR`, and an absolute `WAYLAND_DISPLAY`, then runs beside the user's viewer instead of replacing it. Before this, every test with the real viewer had to kill the user's viewer.

### D11. Only finished frames: ask R's event loop whether R is idle (milestone 3)

PLAN.md §5 says users never see a half-drawn plot. unigd signals each drawing operation but not the end of a plot, and a quiet period alone isn't enough. ggplot pauses for more than 20 ms after `grid.newpage()`, so a blank page used to flash before each ggplot.

A plot is finished when R stops drawing *and* is idle, meaning at the prompt, in `Sys.sleep()`, or waiting for input. R runs its input handlers exactly then. `idle.rs` registers one input handler on a pipe (`addInputHandler(R_InputHandlers, fd, ...)`, declared by hand from `R_ext/eventloop.h`, as in D2). The sequence:
1. After 20 ms with no drawing, the worker writes a byte to the pipe.
2. R runs the handler on the main thread only when it is idle. The handler drains the pipe and wakes the clients.
3. The frame is sent then.
4. If R stays busy, a 500 ms fallback sends whatever is drawn, so long computations that draw as they go still show progress.

The handler never calls into R and holds only short mutexes. In a forked child it drains the pipe but tells no one. It is registered when a device attaches, not on package load.

The R tests cover three cases:
- a plot that pauses for 300 ms of computation mid-draw is sent once;
- an animation loop with `Sys.sleep(0.2)` sends every frame;
- a 1.5 s computation after drawing gives one frame at the fallback, then the final frame.

Live, the first frame sent of a ggplot followed by two more plots was the finished third plot. Latency after `plot()` is 34–68 ms, which is below the milestone 1 figure because R is idle at once.

Side effect: a script that draws several plots without ever being idle (piped input, `source()` without pauses) shows only the last one until R is idle or the 500 ms fallback fires.

### D12. PDF export comes from R; PNG and SVG come from the viewer (milestone 3)

- **PNG** is the raster on screen, at screen resolution. It is encoded off the UI thread with tiny-skia, which resvg already includes.
- **SVG** is the SVG R produced. It is written off the UI thread.
- **PDF:** the planned `svg2pdf` (0.13, the latest) is built on usvg 0.45, and `krilla-svg` 0.8 on usvg 0.47. Neither can share our usvg 0.51 trees, and a second usvg would duplicate the font and text stack. unigd ships a Cairo PDF renderer, so the viewer sends `Export { format: Pdf }` and R answers with the bytes (`Exported`). R retries if busy and gives up after 30 s.
  - Cost: no PDF once the R session has ended; the viewer says so.
  - Benefit: the PDF is what R itself would write, with real fonts and no new dependency.
  - This doesn't touch §2, which decides the display format only.

Protocol version 2 adds `Export` and `Exported`, plus the zoom on `PlotChanged` and `RenderResult`. A version 1 peer gets the "update" message from the handshake.

### D13. Zoom (milestone 3)

`+`, `-` and `0` change a per-window zoom (×1.25 steps, 25%–400%). R lays the plot out on a page `zoom` times smaller, and the result is scaled to the window, so text and symbols grow while the plot still fills the window. The viewer rasterizes as usual.

unigd's C API multiplies the output size by its `scale` argument; its R function `ugd_render` divides first. `Api::render` now does the same, so every caller asks for the output size it wants. The R test "a zoomed request keeps the window size" checks for an 800x600 SVG with a 640x480 viewBox at zoom 1.25. Before this fix, the viewer got a 1000x750 frame and shrank it, so zoom had no visible effect.

### D14. Controls, keys, configuration (milestone 3)

- **Controls:** previous, "n / N" (with the zoom when it isn't 100%), next, and a menu with copy, save, zoom, fullscreen and delete. They sit in a pill at the top centre, because toasts and the busy pill use the bottom. A crossfade (200 ms) shows them on pointer motion or when the pointer enters the window, and hides them after 1.5 s idle or when the pointer leaves. They stay while hovered or while the menu is open. These are the controls PLAN.md §5 asks for, so no permanent UI element was added.
- **Theme:** the controls and pill use libadwaita's `@window_bg_color` and `@window_fg_color`, so they follow the system theme. On this machine that includes the user's own `gtk.css` (a palette generated from kitty), so they appear black and green here. The plot is never recoloured.
- **Keys:** window actions (`win.previous`, …) bound with `set_accels_for_action` from the config, using the defaults from PLAN.md §5 plus obvious synonyms (arrows, PgUp/PgDn, Home/End, Ctrl+C/S/W, F11, keypad). `+` is matched as `plus` and `<Shift>plus`, and `=` also zooms in.
- **Delete:** the plot is hidden at once, with an Undo toast for 5 s. `RemovePlot` goes to R only when the toast closes without Undo; R's `PlotRemoved` and `History` then confirm it.
- **Config** (`config.toml`, all optional): `default_size`, `decorations` (`client`/`none`), `follow_newest` (default true, as PLAN.md asks), `history_limit` and `[keys]`.
  - `history_limit` defaults to 50 plots per session. Beyond that, the viewer asks R to remove the oldest, which bounds memory in both R and the viewer. 0 means no limit. This is a judgement call; the plan named the setting but not a default.
  - Unknown keys and wrong types are errors, not silently ignored: the defaults are used and one line goes to stderr.
- **Focus:** a rule with `no_initial_focus = true` (Hyprland 0.57 Lua) keeps focus in the editor. Tested live: without the rule the new viewer window took focus from kitty; with it, kitty kept focus. The rule was added with `hyprctl eval` and disabled again afterwards; the user's config files were not touched. It is documented in the README.

### D15. Emoji: keep R's widths (milestone 3, closes the D4 caveat)

PLAN.md §5: "Text MUST match the widths R used for layout." unigd measures emoji too narrowly, and resvg honours `textLength`, so emoji strings are squeezed horizontally but fit exactly where R placed them. Dropping `textLength` for such strings would draw them wider than R's layout, so they could overlap axis labels or legends. That would break the MUST. Decision: keep `textLength`. The real fix belongs in R's text measurement (unigd/systemfonts using a fallback font for emoji), so it could be reported upstream.

## Dependencies

- `extendr-api` 0.9: R bindings for the R package (decided in PLAN.md §2).
- `gtk4` 0.11, `libadwaita` 0.9: viewer UI (decided in PLAN.md §2).
- `resvg` 0.51 (with `usvg`, `tiny-skia`, `fontdb`): SVG rasterization (decided in PLAN.md §2).
- `serde` 1 (derive) and `postcard` 1: protocol messages. postcard is a small, `no_std`-capable, stable binary format with no schema compiler; serde derive keeps message types plain Rust enums.
- `async-channel` 2: the server and render threads send to the GTK main loop, which awaits the channel in `glib::spawn_future_local`, so the UI thread never blocks. glib's own channel was removed from gtk-rs.
- `proptest` 1 (dev only): fuzzes the frame decoder and handshake with random bytes.
- `toml` 1 (parse and serde only) and `serde` 1 in the viewer: reads the optional `config.toml` (PLAN.md §5 names TOML).
- Considered and not added: `svg2pdf` and `krilla-svg` (their usvg versions don't match ours; see D12).

## Measurements

Hardware: Intel Core i5-10310U (4 cores, 8 threads), 15 GB RAM, Arch Linux, kernel 7.3, Hyprland 0.57, eDP-1 plus DP-5 at scale 1, R 4.6.2, release builds. Milestone 0 timings are in D3 and D4.

Timestamps come from `RPLOT_DEBUG=1` logs (R side, client worker and viewer share the wall clock). "Ready" means the raster is uploaded, which is the last step before GTK draws it on the next frame (about 16 ms at 60 Hz).

| §6 target | Measured (milestone 1) | Met? |
|---|---|---|
| Plot visible < 100 ms after R finishes, viewer running | Base plots at 948x1038: 75–80 ms from `plot()` returning to ready (20 ms debounce + about 20 ms unigd SVG + transfer + about 36 ms raster), so roughly 90–95 ms on screen | Yes, narrowly |
| First plot including viewer start < 500 ms | 305 ms for `plot()` to return (GTK start, connect, `HelloAck`), 355 ms to the first raster on screen | Yes |
| Redraw after resize < 200 ms | ggplot2 (mpg scatter, colour legend), R idle in `Sys.sleep`: 165–190 ms from the compositor resize to ready, so 180–205 ms on screen. With a 120 ms settle it was 224–238 ms. | Borderline |
| 100k-point scatter must not block | `plot()` returns in 21 ms and R is free immediately. The viewer has the plot ready 510 ms later: 90 ms for the debounce plus the unigd SVG, then 414 ms to parse and rasterize. The UI stays responsive because parsing and rasterizing run on the render thread. | R never blocked; the display itself is slow |

The 100k case is slow because usvg parses 100k `<circle>` elements. Fixing that would take a different input format than SVG, which is a PLAN.md §2 decision, so it was not changed.

**Milestone 2** (live viewer, isolated, base plot at 700x500 to 900x650, `hyprctl` resizes while R ran `Sys.sleep(10)`):
- `Sys.sleep(10)` took 10.012 s, so resizes and history requests never interrupted R. R tests check the same against a request every 100 ms (sleep stays within 1.95–2.5 s).
- Resize to ready: 80–110 ms for a base plot, with a 75 ms settle plus R's redraw and the raster. The ggplot2 figure is in the milestone 1 table above.
- History step (`h`): the cached plot shows scaled within 60 ms, and sharp at the window size after 100 ms.
- Resize while R computes (a 4 s busy loop): `Busy` after 100 ms, the pill after 300 ms, and the sharp frame 26 ms after R became free.
- A screen recording of the run, sampled every 0.5 s, shows no blank or garbled frames. The recording is not in the repository because it also captured the terminal behind the window.

## Untested

- After the fix, GTK sharpness was verified at 1.25x–2x on a headless Hyprland output and at 1x on eDP-1, but not recaptured on the physical panel at 1.5x. The compositor path is the same.
- Emoji are drawn squeezed to R's widths by decision (D15); a real fix would need R-side measurement.
- Milestone 3, not exercised live:
  - Copy (`y`) was not run, because it would overwrite the user's clipboard. It is one GTK call (`clipboard().set_texture`).
  - The save dialog was not driven. The PDF path through R is covered by an R test, but the dialog and writing PNG and SVG files were not.
  - Undo needs a click on the toast button and was not tested. Delete without Undo was tested live, and R removed the plot.
  - Fading in on real mouse movement. After a pointer warp with `hyprctl`, the controls did not appear within 0.4 s, even with an enter handler added. They appeared later in the same run (screenshot after the zoom keys), so the reveal works, but which event triggered it is unknown. A warp may not send pointer events the way a real mouse does. A real mouse needs checking.
  - Keypad keys, `decorations = "none"` on screen, and fractional scales with the controls.
- The quartz comparison (milestone 3's acceptance) is the user's.
- R.nvim: the agent tested the viewer from plain `R --interactive` only, not from R.nvim. The connection path does not depend on the front end, but it is untested there.
- Resizes in milestones 1 and 2 were made with `hyprctl` (single steps plus a burst of 12 steps 30 ms apart), not with a mouse drag. The burst led to one request, 75 ms after the last step.
- History keys were sent with Hyprland's `send_shortcut`. `h` and `l` were tested live; `g`, `G`, Home, End and PageUp/PageDown share the code path but were not pressed.
