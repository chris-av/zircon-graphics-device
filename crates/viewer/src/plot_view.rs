//! The widget that shows a plot frame.
//!
//! When the frame was rendered for the widget's current size and scale it is
//! drawn 1:1 in device pixels. Otherwise (while resizing, or before the
//! sharp redraw arrives) the last frame is scaled to fit, centred on the
//! plot's own background colour.
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};
use std::cell::{Cell, RefCell};

/// A rasterized plot frame ready to draw.
#[derive(Clone)]
pub struct Frame {
    pub texture: gdk::MemoryTexture,
    /// The texture's pixels (premultiplied RGBA), for saving as PNG off the
    /// UI thread.
    pub pixels: glib::Bytes,
    pub plot_id: u32,
    pub rev: u32,
    pub scale: f64,
    pub background: gdk::RGBA,
}

impl Frame {
    /// Logical size the frame covers.
    pub fn logical_size(&self) -> (f64, f64) {
        (
            self.texture.width() as f64 / self.scale,
            self.texture.height() as f64 / self.scale,
        )
    }
}

type ResizeFn = Box<dyn Fn(i32, i32, f64)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PlotView {
        pub frame: RefCell<Option<Frame>>,
        pub on_resize: RefCell<Option<ResizeFn>>,
        pub last_size: Cell<(i32, i32)>,
        pub last_scale: Cell<f64>,
        pub scale_handler: RefCell<Option<(gdk::Surface, glib::SignalHandlerId)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PlotView {
        const NAME: &'static str = "RplotPlotView";
        type Type = super::PlotView;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for PlotView {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_hexpand(true);
            obj.set_vexpand(true);
            obj.set_focusable(true);
        }
    }

    impl WidgetImpl for PlotView {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            // Any size works: the plot is re-laid out by R for the new size.
            (1, 1, -1, -1)
        }

        fn realize(&self) {
            self.parent_realize();
            let obj = self.obj();
            if let Some(surface) = obj.native().and_then(|n| n.surface()) {
                let weak = obj.downgrade();
                let id = surface.connect_scale_notify(move |_| {
                    if let Some(v) = weak.upgrade() {
                        v.imp().notify_size();
                        v.queue_draw();
                    }
                });
                self.scale_handler.replace(Some((surface, id)));
            }
        }

        fn unrealize(&self) {
            if let Some((surface, id)) = self.scale_handler.take() {
                surface.disconnect(id);
            }
            self.parent_unrealize();
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            self.notify_size();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let frame = self.frame.borrow();
            let Some(frame) = frame.as_ref() else {
                return;
            };
            let scale = self.scale();
            let (fw, fh) = frame.logical_size();
            let exact = (fw - w as f64).abs() < 0.5
                && (fh - h as f64).abs() < 0.5
                && (frame.scale - scale).abs() < 1e-6;
            if exact {
                // 1:1 in device pixels. A texture-scale node would render at
                // logical resolution and resample (DECISIONS.md D5).
                let (pw, ph) = (frame.texture.width() as f32, frame.texture.height() as f32);
                snapshot.save();
                snapshot.scale(1.0 / scale as f32, 1.0 / scale as f32);
                snapshot.append_texture(&frame.texture, &graphene::Rect::new(0.0, 0.0, pw, ph));
                snapshot.restore();
                return;
            }
            // Preview: fit the old frame into the new size, centred.
            snapshot.append_color(&frame.background, &graphene::Rect::new(0.0, 0.0, w, h));
            let k = (w as f64 / fw).min(h as f64 / fh);
            let (dw, dh) = ((fw * k) as f32, (fh * k) as f32);
            let rect = graphene::Rect::new((w - dw) / 2.0, (h - dh) / 2.0, dw, dh);
            snapshot.append_scaled_texture(&frame.texture, gsk::ScalingFilter::Linear, &rect);
        }
    }

    impl PlotView {
        pub fn scale(&self) -> f64 {
            self.obj()
                .native()
                .and_then(|n| n.surface())
                .map_or(1.0, |s| s.scale())
        }

        pub fn notify_size(&self) {
            let obj = self.obj();
            let size = (obj.width(), obj.height());
            let scale = self.scale();
            if size.0 <= 0 || size.1 <= 0 {
                return;
            }
            if size == self.last_size.get() && (scale - self.last_scale.get()).abs() < 1e-9 {
                return;
            }
            self.last_size.set(size);
            self.last_scale.set(scale);
            if let Some(cb) = self.on_resize.borrow().as_ref() {
                cb(size.0, size.1, scale);
            }
        }
    }
}

glib::wrapper! {
    pub struct PlotView(ObjectSubclass<imp::PlotView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for PlotView {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl PlotView {
    /// Shows a new frame. The old one stays until this is called, so there
    /// is never a blank frame in between.
    pub fn set_frame(&self, frame: Frame) {
        self.imp().frame.replace(Some(frame));
        self.queue_draw();
    }

    /// Shows nothing (the history is empty).
    pub fn clear_frame(&self) {
        self.imp().frame.replace(None);
        self.queue_draw();
    }

    pub fn frame(&self) -> Option<Frame> {
        self.imp().frame.borrow().clone()
    }

    /// Called with (logical width, logical height, scale) whenever any of them
    /// changes. Debouncing is the caller's job.
    pub fn connect_resized(&self, f: impl Fn(i32, i32, f64) + 'static) {
        self.imp().on_resize.replace(Some(Box::new(f)));
    }

    /// Current (logical width, logical height, scale).
    pub fn current_size(&self) -> (i32, i32, f64) {
        (self.width(), self.height(), self.imp().scale())
    }
}
