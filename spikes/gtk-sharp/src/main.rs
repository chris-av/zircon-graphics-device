//! Milestone 0c spike: is a texture rasterized at physical pixels shown 1:1 by
//! GTK4 on Hyprland at 1x and fractional scales?
//!
//! Draws a 1-physical-pixel checkerboard with a hairline grid every 10 physical
//! pixels. If GTK resamples, the checkerboard turns grey or moiré.
use adw::prelude::*;
use gtk::{gdk, glib, graphene, gsk, subclass::prelude::*};
use std::cell::RefCell;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Sharp {
        pub cache: RefCell<Option<(i32, i32, gdk::MemoryTexture)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Sharp {
        const NAME: &'static str = "SharpPattern";
        type Type = super::Sharp;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Sharp {}

    impl WidgetImpl for Sharp {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let (w, h) = (widget.width() as f64, widget.height() as f64);
            let scale = widget.native().and_then(|n| n.surface()).map(|s| s.scale()).unwrap_or(1.0);
            let (pw, ph) = ((w * scale).round() as i32, (h * scale).round() as i32);
            if pw <= 0 || ph <= 0 {
                return;
            }
            let mut cache = self.cache.borrow_mut();
            let stale = !matches!(&*cache, Some((cw, ch, _)) if *cw == pw && *ch == ph);
            if stale {
                println!("logical {w}x{h} scale {scale} -> physical {pw}x{ph}");
                *cache = Some((pw, ph, pattern(pw, ph)));
            }
            if let Some((_, _, tex)) = &*cache {
                // Draw in device pixels: undo the surface scale and use a plain
                // texture node. A texture-scale node (append_scaled_texture)
                // renders at logical resolution and resamples (see DECISIONS.md D5).
                snapshot.save();
                snapshot.scale(1.0 / scale as f32, 1.0 / scale as f32);
                snapshot.append_texture(tex, &graphene::Rect::new(0.0, 0.0, pw as f32, ph as f32));
                snapshot.restore();
            }
        }
    }
}

glib::wrapper! {
    pub struct Sharp(ObjectSubclass<imp::Sharp>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

fn pattern(w: i32, h: i32) -> gdk::MemoryTexture {
    let (w, h) = (w as usize, h as usize);
    let mut px = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let v = if x % 10 == 0 || y % 10 == 0 {
                // red hairline grid
                [220, 0, 0, 255]
            } else if (x + y) % 2 == 0 {
                [0, 0, 0, 255]
            } else {
                [255, 255, 255, 255]
            };
            px[(y * w + x) * 4..][..4].copy_from_slice(&v);
        }
    }
    gdk::MemoryTexture::new(
        w as i32,
        h as i32,
        gdk::MemoryFormat::R8g8b8a8Premultiplied,
        &glib::Bytes::from_owned(px),
        w * 4,
    )
}

fn offscreen_check(area: &Sharp) {
    let Some(native) = area.native() else { return };
    let Some(renderer) = native.renderer() else { return };
    let scale = native.surface().map(|s| s.scale()).unwrap_or(1.0);
    let (w, h) = (area.width() as f64, area.height() as f64);
    let (pw, ph) = ((w * scale).round() as f32, (h * scale).round() as f32);
    let pat = pattern(pw as i32, ph as i32);
    check_tex("raw pattern", &pat, scale);
    // A: widget paintable
    let paintable = gtk::WidgetPaintable::new(Some(area));
    let snap = gtk::Snapshot::new();
    snap.scale(scale as f32, scale as f32);
    paintable.snapshot(&snap, w, h);
    if let Some(node) = snap.to_node() {
        check_tex("A widget", &renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, pw, ph))), scale);
    }
    // B: texture scale node under transform
    let snap = gtk::Snapshot::new();
    snap.scale(scale as f32, scale as f32);
    snap.append_scaled_texture(&pat, gsk::ScalingFilter::Nearest, &graphene::Rect::new(0.0, 0.0, pw / scale as f32, ph / scale as f32));
    if let Some(node) = snap.to_node() {
        check_tex("B scaled-texture", &renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, pw, ph))), scale);
    }
    // C: texture node with no transform, at physical size
    let snap = gtk::Snapshot::new();
    snap.append_texture(&pat, &graphene::Rect::new(0.0, 0.0, pw, ph));
    if let Some(node) = snap.to_node() {
        check_tex("C plain 1:1", &renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, pw, ph))), scale);
    }
    // D: window-like transform, then undo it and draw a plain texture at device size
    let snap = gtk::Snapshot::new();
    snap.scale(scale as f32, scale as f32);
    snap.scale(1.0 / scale as f32, 1.0 / scale as f32);
    snap.append_texture(&pat, &graphene::Rect::new(0.0, 0.0, pw, ph));
    if let Some(node) = snap.to_node() {
        check_tex("D undo-scale + texture", &renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, pw, ph))), scale);
    }
    // E: plain texture node at logical rect under the transform (no explicit filter)
    let snap = gtk::Snapshot::new();
    snap.scale(scale as f32, scale as f32);
    snap.append_texture(&pat, &graphene::Rect::new(0.0, 0.0, pw / scale as f32, ph / scale as f32));
    if let Some(node) = snap.to_node() {
        check_tex("E texture at logical rect", &renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, pw, ph))), scale);
    }
}

fn check_tex(label: &str, tex: &impl IsA<gdk::Texture>, scale: f64) {
    let tex = tex.upcast_ref::<gdk::Texture>();
    let (tw, th) = (tex.width() as usize, tex.height() as usize);
    let mut buf = vec![0u8; tw * th * 4];
    tex.download(&mut buf, tw * 4);
    // Downloaded as B8G8R8A8_PREMULTIPLIED (native-endian ARGB32).
    let (mut exact, mut alt, mut broken) = (0usize, 0usize, 0usize);
    let px = |x: usize, y: usize| { let i = (y * tw + x) * 4; (buf[i + 2], buf[i + 1], buf[i]) };
    for y in 20..th.saturating_sub(20) {
        for x in 20..tw.saturating_sub(21) {
            let a = px(x, y);
            if matches!(a, (0, 0, 0) | (255, 255, 255) | (220, 0, 0)) { exact += 1; }
            let b = px(x + 1, y);
            let bw = |c: (u8, u8, u8)| c == (0, 0, 0) || c == (255, 255, 255);
            if bw(a) && bw(b) { if a != b { alt += 1 } else { broken += 1 } }
        }
    }
    let total = (tw.saturating_sub(40)) * (th.saturating_sub(40));
    println!("{label} at scale {scale}: {tw}x{th}, exact {:.2}%, alternating {alt}, broken {broken}",
        exact as f64 * 100.0 / total.max(1) as f64);
}

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id("io.github.diorite.SpikeSharp").build();
    app.connect_activate(|app| {
        let area: Sharp = glib::Object::new();
        area.set_hexpand(true);
        area.set_vexpand(true);
        // Redraw when the fractional scale changes.
        let a = area.clone();
        area.connect_realize(move |w| {
            if let Some(s) = w.native().and_then(|n| n.surface()) {
                let a = a.clone();
                s.connect_scale_notify(move |_| a.queue_draw());
            }
        });
        let win = adw::ApplicationWindow::builder()
            .application(app)
            .title("gtk-sharp spike")
            .default_width(400)
            .default_height(300)
            .content(&area)
            .build();
        win.present();
        // Offscreen check: render the widget at the surface scale with the
        // window's own GSK renderer, and test the pixels.
        let a2 = area.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || offscreen_check(&a2));
    });
    app.run()
}
