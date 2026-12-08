//! The Core Animation layer that an AppKit window's surface presents to.

use std::ptr;

use ash::vk;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, NSObject};
use objc2::{ClassType, MainThreadMarker, define_class, extern_class, msg_send};

// Core Animation, whose classes are looked up by name.
#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {}

extern_class!(
    // SAFETY: CALayer is NSObject's subclass, and not only the main thread may use it.
    #[unsafe(super(NSObject))]
    struct CALayer;
);

extern_class!(
    // SAFETY: CAMetalLayer is CALayer's subclass, and not only the main thread may use it.
    #[unsafe(super(CALayer, NSObject))]
    struct CAMetalLayer;
);

define_class!(
    /// A layer made for a view. It's its own delegate, which it refers to weakly.
    ///
    /// AppKit gives a view's layer the view's size, whoever made the layer. When the window moves
    /// to a display of another scale, AppKit gives that scale only to layers it made, and to those
    /// whose delegate says so (`NSViewLayerContentScaleDelegate` in its NSView.h). KosmicKrisp
    /// sizes swapchains by the layer's size and scale. So without the delegate, the window would
    /// go on rendering at the first display's scale.
    // SAFETY: CAMetalLayer asks nothing of its subclasses, and this one has no `Drop`.
    #[unsafe(super(CAMetalLayer))]
    struct ViewLayer;

    impl ViewLayer {
        // SAFETY: the signature is that of NSViewLayerContentScaleDelegate's method.
        #[unsafe(method(layer:shouldInheritContentsScale:fromWindow:))]
        fn takes_scale(
            &self,
            _layer: Option<&CALayer>,
            _scale: f64,
            _window: Option<&AnyObject>,
        ) -> bool {
            true
        }
    }
);

/// A reference to the layer a view shows, which a surface presents to.
pub(super) struct Layer(Retained<CAMetalLayer>);

// SAFETY: the reference is only dropped or its address read. Counting references is atomic, and
// Core Animation lets any thread free a layer.
unsafe impl Send for Layer {}
// SAFETY: as above.
unsafe impl Sync for Layer {}

impl Layer {
    /// The layer of `view`, if it's a `CAMetalLayer`, or a new one in its place.
    ///
    /// - A `CAMetalLayer` stays as it is: an earlier surface made it, or whoever made it scales it.
    /// - Any other layer is replaced, such as the one AppKit makes for winit's views. AppKit then
    ///   stops calling the view's `drawRect:`, which the engine doesn't need. A layer inside
    ///   AppKit's would keep `drawRect:`, but AppKit wouldn't size it.
    ///
    /// # Safety
    ///
    /// `view` must be an `NSView`.
    pub(super) unsafe fn of(view: &AnyObject, _main: MainThreadMarker) -> Self {
        // The pool frees what AppKit autoreleases, whether or not the caller runs in an event.
        autoreleasepool(|_| {
            // SAFETY: the caller guarantees the NSView, used on the main thread, as the marker
            // shows. Its `layer` is a CALayer or nil.
            let old: Option<Retained<CALayer>> = unsafe { msg_send![view, layer] };
            if let Some(Ok(layer)) = old.map(Retained::downcast::<CAMetalLayer>) {
                return Self(layer);
            }
            // SAFETY: as above. `new` returns a layer this owns. The layer's `delegate` is a weak
            // reference, so the layer doesn't keep itself alive. The view takes a reference of its
            // own in `setLayer:`, and sizes the layer there. `setWantsLayer:` comes after it, for a
            // view that had no layer to take this one rather than make its own. The view's `window`
            // is an NSWindow or nil, and the scales are CGFloats.
            unsafe {
                let layer: Retained<ViewLayer> = msg_send![ViewLayer::class(), new];
                let () = msg_send![&layer, setDelegate: &*layer];
                let () = msg_send![view, setLayer: &*layer];
                let () = msg_send![view, setWantsLayer: true];
                // AppKit asks the delegate only about later changes of scale. For a view in no
                // window yet, going into one is such a change.
                let window: Option<Retained<AnyObject>> = msg_send![view, window];
                if let Some(window) = window {
                    let scale: f64 = msg_send![&window, backingScaleFactor];
                    let () = msg_send![&layer, setContentsScale: scale];
                }
                Self(layer.into_super())
            }
        })
    }

    /// The layer as Vulkan takes it. It's live for as long as `self`.
    pub(super) fn as_ptr(&self) -> *const vk::CAMetalLayer {
        ptr::from_ref(&*self.0).cast()
    }
}
