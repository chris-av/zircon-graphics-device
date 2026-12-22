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

## Dependencies

- `extendr-api` 0.9: R bindings for the R package (decided in PLAN.md §2).
- `gtk4` 0.11, `libadwaita` 0.9: viewer UI (decided in PLAN.md §2).
- `resvg` 0.51 (with `usvg`, `tiny-skia`, `fontdb`): SVG rasterization (decided in PLAN.md §2).

## Measurements

Hardware: Intel Core i5-10310U (4 cores, 8 threads), 15 GB RAM, Arch Linux, kernel 7.3, Hyprland, eDP-1 plus DP-5 at scale 1. Full §6 measurements come in milestone 1. Milestone 0 timings are in D3 and D4.

## Untested

- After the fix, GTK sharpness was verified at 1.25x–2x on a headless Hyprland output and at 1x on eDP-1, but not recaptured on the physical panel at 1.5x. The compositor path is the same.
- Emoji width handling is undecided (D4).
