//! Milestone 0b spike: render unigd SVGs with resvg and compare with ragg PNGs.
//! Usage: render-compare <samples_dir> <out_dir>
use resvg::{tiny_skia, usvg};
use std::time::Instant;

fn fc_match(pattern: &str) -> Option<String> {
    let out = std::process::Command::new("fc-match").args(["-f", "%{family[0]}", pattern]).output().ok()?;
    String::from_utf8(out.stdout).ok().filter(|s| !s.is_empty())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (dir, out) = (&args[1], &args[2]);
    std::fs::create_dir_all(out).expect("out dir");

    let opt = usvg::Options::default();
    let t = Instant::now();
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    let sans = fc_match("sans-serif").unwrap_or_else(|| "DejaVu Sans".into());
    let serif = fc_match("serif").unwrap_or_else(|| "DejaVu Serif".into());
    let mono = fc_match("monospace").unwrap_or_else(|| "DejaVu Sans Mono".into());
    println!("fontdb: {} faces in {:.0} ms; sans={sans} serif={serif} mono={mono}",
        db.len(), t.elapsed().as_secs_f64() * 1000.0);
    db.set_sans_serif_family(&sans);
    db.set_serif_family(&serif);
    db.set_monospace_family(&mono);
    let font = usvg::FontdbResolver::new(move || db);
    let resolvers = usvg::Resolvers { font: &font, ..Default::default() };

    let mut names: Vec<_> = std::fs::read_dir(dir).expect("samples dir")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".svg").map(str::to_owned))
        .collect();
    names.sort();

    println!("{:<14} {:>8} {:>9} {:>9} {:>10} {:>10}", "plot", "parse ms", "1x ms", "2x ms", "vs ragg", "vs cairo");
    for name in names {
        let data = std::fs::read(format!("{dir}/{name}.svg")).expect("svg");
        let t = Instant::now();
        let tree = match usvg::Tree::from_data(&data, &opt, &resolvers) {
            Ok(t) => t,
            Err(e) => { println!("{name}: parse error {e}"); continue; }
        };
        let parse = t.elapsed().as_secs_f64() * 1000.0;
        let size = tree.size().to_int_size();
        let mut timings = vec![];
        let mut one_x = None;
        for scale in [1.0f32, 1.5, 2.0] {
            let w = (size.width() as f32 * scale).round() as u32;
            let h = (size.height() as f32 * scale).round() as u32;
            let mut pm = tiny_skia::Pixmap::new(w, h).expect("pixmap");
            let t = Instant::now();
            resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pm.as_mut());
            timings.push(t.elapsed().as_secs_f64() * 1000.0);
            pm.save_png(format!("{out}/{name}.resvg@{scale}x.png")).expect("png");
            if scale == 1.0 { one_x = Some(pm); }
        }
        let Some(r) = one_x else { continue };
        let cmp = |kind: &str| -> String {
            let Ok(refp) = tiny_skia::Pixmap::load_png(format!("{dir}/{name}.{kind}.png")) else { return "n/a".into() };
            if refp.width() != r.width() || refp.height() != r.height() { return "size!".into() }
            // side by side: reference | resvg | diff
            let (w, h) = (r.width(), r.height());
            let mut sbs = tiny_skia::Pixmap::new(w * 3, h).expect("pixmap");
            let mut diff_px = 0u64;
            for y in 0..h {
                for x in 0..w {
                    let i = (y * w + x) as usize;
                    let a = refp.pixels()[i].demultiply();
                    let b = r.pixels()[i].demultiply();
                    let d = (a.red() as i32 - b.red() as i32).abs()
                        .max((a.green() as i32 - b.green() as i32).abs())
                        .max((a.blue() as i32 - b.blue() as i32).abs());
                    if d > 64 { diff_px += 1; }
                    let dv = 255 - d.min(255) as u8;
                    let px = sbs.pixels_mut();
                    px[(y * w * 3 + x) as usize] = refp.pixels()[i];
                    px[(y * w * 3 + w + x) as usize] = r.pixels()[i];
                    px[(y * w * 3 + 2 * w + x) as usize] = tiny_skia::ColorU8::from_rgba(255, dv, dv, 255).premultiply();
                }
            }
            sbs.save_png(format!("{out}/{name}.compare-{kind}.png")).expect("png");
            format!("{:.2}%", diff_px as f64 * 100.0 / (w * h) as f64)
        };
        println!("{:<14} {:>8.1} {:>9.1} {:>9.1} {:>10} {:>10}", name, parse, timings[0], timings[2], cmp("ragg"), cmp("cairo"));
    }
}
