//! Ca adw::Clamp, dar ține conținutul la stânga în loc să îl centreze.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct LeftClamp {
        pub width: std::cell::Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LeftClamp {
        const NAME: &'static str = "RimiMailLeftClamp";
        type Type = super::LeftClamp;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for LeftClamp {}

    impl LayoutManagerImpl for LeftClamp {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(child) = widget.first_child() else {
                return (0, 0, -1, -1);
            };
            let width = self.width.get();
            let (min, natural, ..) = if orientation == gtk::Orientation::Horizontal {
                let (min, ..) = child.measure(orientation, -1);
                (min, min.max(width), -1, -1)
            } else {
                child.measure(orientation, if for_size < 0 { width } else { for_size.min(width) })
            };
            (min, natural, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(child) = widget.first_child() {
                child.allocate(width.min(self.width.get()), height, baseline, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct LeftClamp(ObjectSubclass<imp::LeftClamp>) @extends gtk::LayoutManager;
}

/// Învelește `child` astfel încât să nu depășească `width` pixeli.
pub fn at_most(child: &impl IsA<gtk::Widget>, width: i32) -> adw::Bin {
    let layout: LeftClamp = glib::Object::new();
    layout.imp().width.set(width);
    let bin = adw::Bin::new();
    adw::prelude::BinExt::set_child(&bin, Some(child));
    bin.set_layout_manager(Some(layout));
    bin
}
