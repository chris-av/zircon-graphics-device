//! The rectangular-clip fast path must draw what resvg draws.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use resvg::{tiny_skia, usvg};
use std::path::Path;

fn render_both(svg: &str, scale: f32) -> (tiny_skia::Pixmap, tiny_skia::Pixmap, f64, f64) {
    let fonts = usvg::FontdbResolver::system();
    let resolvers = usvg::Resolvers {
        font: &fonts,
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default(), &resolvers).unwrap();
    let size = tree.size();
    let (w, h) = (
        (size.width() * scale).round() as u32,
        (size.height() * scale).round() as u32,
    );
    let t = tiny_skia::Transform::from_scale(scale, scale);
    let mut a = tiny_skia::Pixmap::new(w, h).unwrap();
    let t0 = std::time::Instant::now();
    resvg::render(&tree, t, &mut a.as_mut());
    let ta = t0.elapsed().as_secs_f64() * 1000.0;
    let mut b = tiny_skia::Pixmap::new(w, h).unwrap();
    let t0 = std::time::Instant::now();
    rplot_viewer::render::draw_group(tree.root(), t, &mut b.as_mut());
    let tb = t0.elapsed().as_secs_f64() * 1000.0;
    (a, b, ta, tb)
}

#[test]
fn fast_clip_matches_resvg_on_samples() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/svg");
    let mut n = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "svg") {
            continue;
        }
        let svg = std::fs::read_to_string(&path).unwrap();
        for scale in [1.0f32, 1.5, 2.0] {
            let (a, b, ta, tb) = render_both(&svg, scale);
            // Pixels differing by more than a small amount: only clip edges
            // may differ (resvg antialiases them, we snap to whole pixels).
            let bad = a
                .pixels()
                .iter()
                .zip(b.pixels())
                .filter(|(p, q)| {
                    let d = |x: u8, y: u8| (x as i32 - y as i32).abs();
                    d(p.red(), q.red())
                        .max(d(p.green(), q.green()))
                        .max(d(p.blue(), q.blue()))
                        > 16
                })
                .count();
            let frac = bad as f64 / a.pixels().len() as f64;
            if let Some(dir) = std::env::var_os("RPLOT_DIFF_DIR") {
                // Diff image: red where the two renderers disagree.
                let mut d = b.clone();
                for (i, (p, q)) in a.pixels().iter().zip(b.pixels()).enumerate() {
                    let dd = |x: u8, y: u8| (x as i32 - y as i32).abs();
                    if dd(p.red(), q.red())
                        .max(dd(p.green(), q.green()))
                        .max(dd(p.blue(), q.blue()))
                        > 16
                    {
                        d.pixels_mut()[i] =
                            tiny_skia::ColorU8::from_rgba(255, 0, 0, 255).premultiply();
                    }
                }
                let name = path.file_stem().unwrap().to_string_lossy();
                d.save_png(Path::new(&dir).join(format!("{name}@{scale}x-diff.png")))
                    .unwrap();
            }
            println!(
                "{} @{scale}x: resvg {ta:.1} ms, fast {tb:.1} ms, differing {:.3}%",
                path.file_name().unwrap().to_string_lossy(),
                frac * 100.0
            );
            assert!(
                frac < 0.005,
                "{} at {scale}x differs in {:.3}% of pixels",
                path.display(),
                frac * 100.0
            );
        }
        n += 1;
    }
    assert!(n >= 5, "expected sample SVGs in {}", dir.display());
}
