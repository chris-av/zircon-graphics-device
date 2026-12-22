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
    pub session: u64,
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
    cache: VecDeque<((u64, u32, u32), Arc<usvg::Tree>)>,
}

const TREE_CACHE: usize = 8;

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
        let key = (job.session, job.plot_id, job.rev);
        if let Some((_, t)) = self.cache.iter().find(|(k, _)| *k == key) {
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
        self.cache.push_front((key, tree.clone()));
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
            session: u64::MAX,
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
        resvg::render(
            &tree,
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
        crate::log!("could not start render thread: {e}");
    }
    (queue, rx)
}
