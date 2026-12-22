//! Render worker: parses SVG and rasterizes it at physical pixels on its own
//! thread. Implements [`PlotRenderer`]; the UI only sees finished pixels.
use resvg::{tiny_skia, usvg};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

/// What the UI needs to draw a frame.
pub struct Raster {
    /// Which window slot asked for it.
    pub slot: u64,
    /// Identifies the plot frame: (plot id, revision).
    pub plot_id: u32,
    pub rev: u32,
    /// Physical size of `pixels` (RGBA, premultiplied, tightly packed).
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    /// The scale the frame was rasterized for; logical size = physical / scale.
    pub scale: f64,
    /// Background colour sampled from the plot's corner, for letterboxing.
    pub background: [u8; 4],
    pub render_ms: f64,
}

pub struct Job {
    pub slot: u64,
    pub plot_id: u32,
    pub rev: u32,
    pub svg: Arc<str>,
    pub scale: f64,
}

/// Turns SVG into pixels. A trait so another renderer (librsvg, GPU) could
/// replace resvg without touching the UI.
pub trait PlotRenderer: Send {
    fn render(&mut self, job: &Job) -> Result<Raster, String>;
    /// Loads fonts and other lazy state before the first plot arrives.
    fn warm_up(&mut self) {}
}

/// resvg with a small cache of parsed trees.
pub struct ResvgRenderer {
    options: usvg::Options,
    fonts: Arc<usvg::FontdbResolver>,
    /// Parsed trees, keyed by the SVG text itself (an `Arc` held here, so
    /// pointer equality is reliable): a redraw at a new size keeps the plot's
    /// revision but is a different document.
    cache: VecDeque<(Arc<str>, Arc<usvg::Tree>)>,
}

const TREE_CACHE: usize = 8;

impl Default for ResvgRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl ResvgRenderer {
    pub fn new() -> Self {
        let fonts = usvg::FontdbResolver::new(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            // Resolve the generic families the way R (systemfonts) does:
            // through fontconfig.
            if let Some(f) = fc_match("sans-serif") {
                db.set_sans_serif_family(f);
            }
            if let Some(f) = fc_match("serif") {
                db.set_serif_family(f);
            }
            if let Some(f) = fc_match("monospace") {
                db.set_monospace_family(f);
            }
            db
        });
        let options = usvg::Options {
            // Untrusted input: no directory to resolve relative paths against.
            resources_dir: None,
            ..Default::default()
        };
        ResvgRenderer {
            options,
            fonts: Arc::new(fonts),
            cache: VecDeque::new(),
        }
    }

    fn tree(&mut self, job: &Job) -> Result<Arc<usvg::Tree>, String> {
        if let Some((_, t)) = self.cache.iter().find(|(k, _)| Arc::ptr_eq(k, &job.svg)) {
            return Ok(t.clone());
        }
        let resolvers = usvg::Resolvers {
            image_href: usvg::ImageHrefResolver {
                // Embedded data: URIs (R rasters) are fine.
                resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
                // Never load files or URLs named by the SVG.
                resolve_string: Box::new(|_, _, _| None),
            },
            font: self.fonts.as_ref(),
        };
        let tree = usvg::Tree::from_str(&job.svg, &self.options, &resolvers)
            .map_err(|e| format!("SVG parse error: {e}"))?;
        let tree = Arc::new(tree);
        self.cache.push_front((job.svg.clone(), tree.clone()));
        self.cache.truncate(TREE_CACHE);
        Ok(tree)
    }
}

fn fc_match(pattern: &str) -> Option<String> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{family[0]}", pattern])
        .output()
        .ok()?;
    String::from_utf8(out.stdout).ok().filter(|s| !s.is_empty())
}

impl PlotRenderer for ResvgRenderer {
    fn warm_up(&mut self) {
        let job = Job {
            slot: 0,
            plot_id: 0,
            rev: 0,
            svg: Arc::from(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><text x="0" y="9" style="font-family: sans-serif">x</text></svg>"#,
            ),
            scale: 1.0,
        };
        let _ = self.render(&job);
        self.cache.clear();
    }

    fn render(&mut self, job: &Job) -> Result<Raster, String> {
        let t = std::time::Instant::now();
        let tree = self.tree(job)?;
        let size = tree.size();
        let scale = job.scale.clamp(0.25, 8.0) as f32;
        let w = (size.width() * scale).round().max(1.0) as u32;
        let h = (size.height() * scale).round().max(1.0) as u32;
        let mut pm = tiny_skia::Pixmap::new(w, h)
            .ok_or_else(|| format!("cannot allocate a {w}x{h} frame"))?;
        // Exact physical scale per axis, so the frame maps 1:1 to pixels.
        let sx = w as f32 / size.width();
        let sy = h as f32 / size.height();
        draw_group(
            tree.root(),
            tiny_skia::Transform::from_scale(sx, sy),
            &mut pm.as_mut(),
        );
        let background = pm.pixel(0, 0).map_or([255, 255, 255, 255], |p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        });
        Ok(Raster {
            slot: job.slot,
            plot_id: job.plot_id,
            rev: job.rev,
            width: w,
            height: h,
            pixels: pm.take(),
            scale: job.scale,
            background,
            render_ms: t.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

/// Renders a group's children, handling R's rectangular clips without
/// resvg's general clip path machinery.
///
/// resvg clips a group by rendering it into a full-canvas layer and applying
/// a full-canvas mask, which made a typical ggplot 7x slower to draw
/// (DECISIONS.md D6). R only ever clips to axis-aligned rectangles, so a
/// clip that covers the canvas is skipped and any other is drawn into a
/// layer the size of the clip rectangle. Everything else goes to resvg.
pub fn draw_group(
    group: &usvg::Group,
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::PixmapMut,
) {
    for child in group.children() {
        if let usvg::Node::Group(g) = child {
            if let Some(rect) = simple_rect_clip(g, transform) {
                let inner = transform.pre_concat(g.transform());
                let (w, h) = (pixmap.width() as f32, pixmap.height() as f32);
                if rect.left() <= 0.0
                    && rect.top() <= 0.0
                    && rect.right() >= w
                    && rect.bottom() >= h
                {
                    draw_group(g, inner, pixmap);
                    continue;
                }
                // Cover every pixel the rectangle touches, then scale border
                // pixels by their coverage: the same result as an
                // antialiased rectangular mask, at the cost of the border.
                let x0 = rect.left().floor().clamp(0.0, w) as i32;
                let y0 = rect.top().floor().clamp(0.0, h) as i32;
                let x1 = rect.right().ceil().clamp(0.0, w) as i32;
                let y1 = rect.bottom().ceil().clamp(0.0, h) as i32;
                if x1 > x0 && y1 > y0 {
                    let (lw, lh) = ((x1 - x0) as u32, (y1 - y0) as u32);
                    if let Some(mut layer) = tiny_skia::Pixmap::new(lw, lh) {
                        draw_group(
                            g,
                            inner.post_translate(-x0 as f32, -y0 as f32),
                            &mut layer.as_mut(),
                        );
                        apply_edge_coverage(&mut layer, x0, y0, rect);
                        pixmap.draw_pixmap(
                            x0,
                            y0,
                            layer.as_ref(),
                            &tiny_skia::PixmapPaint::default(),
                            tiny_skia::Transform::identity(),
                            None,
                        );
                    }
                }
                continue;
            }
        }
        // resvg::render_node positions the node by its absolute bounding box;
        // pre-translating by the same box cancels that, so `transform` applies.
        match child.abs_layer_bounding_box() {
            Some(bbox) => {
                resvg::render_node(child, transform.pre_translate(bbox.x(), bbox.y()), pixmap);
            }
            // usvg gives horizontal and vertical lines no layer box (their fill
            // area is zero), so render_node can't draw them: stroke them here.
            None => {
                if let usvg::Node::Path(p) = child {
                    stroke_line(p, transform, pixmap);
                }
            }
        }
    }
}

/// Strokes a path that has no fill area, as resvg would: solid colour,
/// the path's stroke settings and antialiasing mode.
fn stroke_line(p: &usvg::Path, transform: tiny_skia::Transform, pixmap: &mut tiny_skia::PixmapMut) {
    if !p.is_visible() {
        return;
    }
    let Some(stroke) = p.stroke() else { return };
    // R only produces solid strokes; a gradient on a zero-area line is not
    // worth supporting.
    let usvg::Paint::Color(c) = stroke.paint() else {
        return;
    };
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(
        c.red,
        c.green,
        c.blue,
        (stroke.opacity().get() * 255.0).round() as u8,
    );
    paint.anti_alias = p.rendering_mode().use_shape_antialiasing();
    pixmap.stroke_path(p.data(), &paint, &stroke.to_tiny_skia(), transform, None);
}

/// Scales the layer's border pixels (at device offset `x0`, `y0`) by how much
/// of each pixel lies inside `rect`.
fn apply_edge_coverage(layer: &mut tiny_skia::Pixmap, x0: i32, y0: i32, rect: tiny_skia::Rect) {
    let (w, h) = (layer.width() as usize, layer.height() as usize);
    let cover = |p: f32, lo: f32, hi: f32| ((p + 1.0).min(hi) - p.max(lo)).clamp(0.0, 1.0);
    let cx: Vec<f32> = (0..w)
        .map(|i| cover((x0 + i as i32) as f32, rect.left(), rect.right()))
        .collect();
    let cy: Vec<f32> = (0..h)
        .map(|j| cover((y0 + j as i32) as f32, rect.top(), rect.bottom()))
        .collect();
    let data = layer.data_mut();
    let mut scale = |i: usize, j: usize| {
        let c = cx[i] * cy[j];
        if c < 1.0 {
            let k = (j * w + i) * 4;
            for v in &mut data[k..k + 4] {
                *v = (*v as f32 * c).round() as u8;
            }
        }
    };
    for (j, &c) in cy.iter().enumerate() {
        if c < 1.0 {
            (0..w).for_each(|i| scale(i, j));
        } else {
            for i in [0, w - 1] {
                scale(i, j);
            }
        }
    }
}

/// If `g`'s only special property is a clip to an axis-aligned rectangle,
/// that rectangle in device pixels.
fn simple_rect_clip(g: &usvg::Group, transform: tiny_skia::Transform) -> Option<tiny_skia::Rect> {
    let clip = g.clip_path()?;
    if g.mask().is_some()
        || !g.filters().is_empty()
        || g.opacity().get() < 1.0
        || g.blend_mode() != usvg::BlendMode::Normal
        || clip.clip_path().is_some()
    {
        return None;
    }
    let [usvg::Node::Path(p)] = clip.root().children() else {
        return None;
    };
    if !p.is_visible() || !clip.root().transform().is_identity() {
        return None;
    }
    // A rectangle: every point lies on a corner of the bounding box.
    let b = p.data().bounds();
    let on_corner = |q: &tiny_skia::Point| {
        ((q.x - b.left()).abs() < 1e-3 || (q.x - b.right()).abs() < 1e-3)
            && ((q.y - b.top()).abs() < 1e-3 || (q.y - b.bottom()).abs() < 1e-3)
    };
    let pts = p.data().points();
    if !(4..=5).contains(&pts.len()) || !pts.iter().all(on_corner) {
        return None;
    }
    let t = transform
        .pre_concat(g.transform())
        .pre_concat(clip.transform());
    // Only scale and translate keep the rectangle axis-aligned.
    if t.kx != 0.0 || t.ky != 0.0 {
        return None;
    }
    b.transform(t)
}

/// A queue holding at most one pending job per window slot: a new job for a
/// slot replaces the old one, so a burst of updates renders only the newest.
#[derive(Clone)]
pub struct Queue {
    inner: Arc<(Mutex<QueueState>, Condvar)>,
}

#[derive(Default)]
struct QueueState {
    pending: HashMap<u64, Job>,
    order: VecDeque<u64>,
}

impl Queue {
    pub fn push(&self, job: Job) {
        let (lock, cv) = &*self.inner;
        if let Ok(mut st) = lock.lock() {
            let slot = job.slot;
            if st.pending.insert(slot, job).is_none() {
                st.order.push_back(slot);
            }
            cv.notify_one();
        }
    }

    fn pop(&self) -> Option<Job> {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock().ok()?;
        loop {
            while let Some(slot) = st.order.pop_front() {
                if let Some(job) = st.pending.remove(&slot) {
                    return Some(job);
                }
            }
            st = cv.wait(st).ok()?;
        }
    }
}

/// A finished frame, or (slot, error message).
pub type RenderResult = Result<Raster, (u64, String)>;

/// Starts the worker thread. Results arrive on the returned channel.
pub fn start(
    mut renderer: Box<dyn PlotRenderer>,
) -> (Queue, async_channel::Receiver<RenderResult>) {
    let queue = Queue {
        inner: Arc::new((Mutex::new(QueueState::default()), Condvar::new())),
    };
    let (tx, rx) = async_channel::unbounded();
    let q = queue.clone();
    let spawned = std::thread::Builder::new()
        .name("rplot-render".into())
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| renderer.warm_up()));
            while let Some(job) = q.pop() {
                let slot = job.slot;
                // A panic in a renderer must not take the viewer down.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    renderer.render(&job)
                }))
                .unwrap_or_else(|_| Err("renderer panicked".into()));
                if tx.send_blocking(result.map_err(|e| (slot, e))).is_err() {
                    break;
                }
            }
        });
    if let Err(e) = spawned {
        log!("could not start render thread: {e}");
    }
    (queue, rx)
}
