//! Web pages as mod elements: macOS only, and off unless settings.json sets `native_views`.
//!
//! `native_web(url)` shows an http(s) page in a system web view. It is a [`gpui::NativeView`]: a platform
//! view GPUI composites beneath its own drawing, so popups and anything painted later cover it, and
//! it moves, clips and hides with its element. Its pixels never pass through GPUI's renderer.
//!
//! A page belongs to the mod copies that show it and is detached when the last of them closes.

use gpui::AnyElement;
use herdr_shell::{
    ArgumentDescriptor, ArgumentSchema, COMPONENT_REGISTRY_API_VERSION, ComponentArgument, ComponentDescriptor,
    ComponentMaterializer, ComponentPayload, ComponentRegistry, ConstructorDescriptor, DEFAULT_COMPONENT_MODULE,
    FrozenComponentRegistry, MaterializeRequest,
};
use std::sync::Arc;

/// Whether a mod may create a native view here, and what to tell it when it may not.
fn admit(enabled: bool) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("native views are only supported on macOS".into());
    }
    if !enabled {
        return Err("native views are off: set \"native_views\": true in settings.json".into());
    }
    Ok(())
}

/// The person's choice. `herdr-app check` loads a mod before any settings are applied, so it reads
/// settings.json itself: a mod that uses these passes its check exactly when it would run.
fn enabled() -> bool {
    crate::settings::get().native_views || (crate::mods::checking() && crate::settings::load_person().is_ok_and(|person| person.native_views))
}

/// The same reach `fetch` has: pages over http(s), nothing local.
fn web_address(url: &str) -> Result<String, String> {
    if url.starts_with("https://") || url.starts_with("http://") {
        Ok(url.to_owned())
    } else {
        Err("native_web shows http(s) pages only".into())
    }
}

/// The elements mods import from the shell's component module. Declared on every platform, so
/// the typings are the same everywhere; creating one fails where it cannot work.
pub fn components() -> FrozenComponentRegistry {
    let mut registry = ComponentRegistry::new(COMPONENT_REGISTRY_API_VERSION, DEFAULT_COMPONENT_MODULE).expect("the component module is free");
    registry
        .register(
            ComponentDescriptor::new("NativeWeb", Arc::new(Native))
                .with_constructors(vec![ConstructorDescriptor::new(
                    "native_web",
                    vec![ArgumentDescriptor::new("url", ArgumentSchema::String)],
                    move |args| {
                        admit(enabled())?;
                        let Some(ComponentArgument::String(url)) = args.first() else { return Err("native_web needs a url".into()) };
                        Ok(ComponentPayload::new(web_address(url)?))
                    },
                )])
                .with_documentation(
                    "An http(s) page in a system web view, composited beneath Herdr's own drawing: popups cover it, and it takes its own pointer and keyboard input. macOS only; needs `native_views: true` in settings.json. Fills its parent unless sized.",
                ),
        )
        .expect("NativeWeb registers");
    registry.freeze().expect("the native catalog freezes")
}

struct Native;

impl ComponentMaterializer for Native {
    fn materialize(&self, request: MaterializeRequest<'_>) -> anyhow::Result<AnyElement> {
        #[cfg(target_os = "macos")]
        return mac::materialize(request);
        #[cfg(not(target_os = "macos"))]
        {
            let _ = request;
            anyhow::bail!("native views are only supported on macOS")
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use gpui::{AnyElement, App, IntoElement as _, ParentElement as _, Refineable as _, Styled as _, div};
    use herdr_shell::MaterializeRequest;
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    use std::{cell::RefCell, collections::HashMap, ffi::c_void, ptr::NonNull};

    #[link(name = "WebKit", kind = "framework")]
    unsafe extern "C" {}

    /// One platform view and how many mod copies show it.
    struct Slot {
        native: gpui::NativeView,
        window: gpui::AnyWindowHandle,
        owners: usize,
    }

    thread_local! {
        /// The attached pages by address: mod copies naming the same page share one view.
        static SLOTS: RefCell<HashMap<String, Slot>> = RefCell::new(HashMap::new());
    }

    pub(super) fn materialize(mut request: MaterializeRequest<'_>) -> anyhow::Result<AnyElement> {
        // The view asks for all of its parent. A bare block is only as tall as its content, which
        // would leave the view no height and never shown: fill the parent unless the mod sizes it.
        let mut wrapper = div().size_full();
        wrapper.style().refine(&request.take_style());
        // A check has no window to put a view in.
        if crate::mods::checking() {
            return Ok(wrapper.into_any_element());
        }
        let url = request.payload().downcast_ref::<String>().ok_or_else(|| anyhow::anyhow!("not a native element"))?.clone();
        let effects = request.app_effects()?;
        let native = request.with_window_app(|window, cx| {
            let native = match attached(&url, window) {
                Some(native) => native,
                None => attach(url.clone(), make_view(&url)?, window, cx)?,
            };
            // Each mod copy showing the view holds it, once; its hold ends when the copy closes.
            let held = url.clone();
            effects.replace(format!("native-view:{url}"), "", window, cx, move |_| {
                hold(&held);
                Box::new(move |_: &mut App| release(&held))
            })?;
            Ok(native)
        })?;
        Ok(wrapper.child(native).into_any_element())
    }

    /// The view already attached to this window for `url`.
    fn attached(url: &str, window: &gpui::Window) -> Option<gpui::NativeView> {
        SLOTS.with_borrow(|slots| slots.get(url).filter(|slot| slot.window == window.window_handle()).map(|slot| slot.native.clone()))
    }

    /// Puts `view` in the window, hidden until its element is painted.
    pub(super) fn attach(url: String, view: Retained<AnyObject>, window: &mut gpui::Window, cx: &mut App) -> anyhow::Result<gpui::NativeView> {
        let pointer = NonNull::new(Retained::as_ptr(&view) as *mut c_void).expect("a live view");
        // SAFETY: `view` is a live NSView in no view hierarchy; GPUI retains it and owns its place.
        let native = unsafe { gpui::NativeView::new(pointer, window, cx) }?;
        // Shown for the frame or two the view trails its element after a move or resize.
        native.set_background(crate::settings::color("background"), cx);
        SLOTS.with_borrow_mut(|slots| {
            let owners = slots.get(&url).map_or(0, |old| old.owners);
            tracing::debug!("native view attached: {url}");
            slots.insert(url, Slot { native: native.clone(), window: window.window_handle(), owners });
        });
        Ok(native)
    }

    pub(super) fn hold(url: &str) {
        SLOTS.with_borrow_mut(|slots| {
            if let Some(slot) = slots.get_mut(url) {
                slot.owners += 1;
            }
        });
    }

    /// Ends one hold. Dropping the last one drops GPUI's handle, which takes the view out of the window.
    pub(super) fn release(url: &str) {
        SLOTS.with_borrow_mut(|slots| {
            let unheld = slots.get_mut(url).is_some_and(|slot| {
                slot.owners = slot.owners.saturating_sub(1);
                slot.owners == 0
            });
            if unheld {
                tracing::debug!("native view detached: {url}");
                slots.remove(url);
            }
        });
    }

    #[cfg(test)]
    pub(super) fn is_attached(url: &str) -> bool {
        SLOTS.with_borrow(|slots| slots.contains_key(url))
    }

    fn make_view(url: &str) -> anyhow::Result<Retained<AnyObject>> {
        let class = objc2::runtime::AnyClass::get(c"WKWebView").ok_or_else(|| anyhow::anyhow!("WebKit is not available"))?;
        let text = objc2_foundation::NSString::from_str(url);
        // SAFETY: plain WebKit calls on the main thread (render runs there).
        unsafe {
            let address: *mut AnyObject = msg_send![class!(NSURL), URLWithString: &*text];
            anyhow::ensure!(!address.is_null(), "not a URL: {url}");
            let view: Retained<AnyObject> = msg_send![class, new];
            // Pinch zooms the page, as in Safari (off by default in a bare web view).
            let _: () = msg_send![&*view, setAllowsMagnification: true];
            let request: *mut AnyObject = msg_send![class!(NSURLRequest), requestWithURL: address];
            let _: *mut AnyObject = msg_send![&*view, loadRequest: request];
            Ok(view)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_declares_the_element() {
        let types = herdr_shell::type_declarations(&components());
        assert!(types.contains("native_web"), "native_web is missing from the typings");
    }

    #[test]
    fn elements_are_refused_where_they_cannot_work_and_until_enabled() {
        if cfg!(target_os = "macos") {
            assert_eq!(admit(true), Ok(()));
            assert!(admit(false).unwrap_err().contains("native_views"));
        } else {
            for enabled in [false, true] {
                assert!(admit(enabled).unwrap_err().contains("macOS"));
            }
        }
        // Off unless the person turns it on.
        assert!(!crate::settings::Person::default().native_views);
    }

    #[test]
    fn a_web_view_takes_http_pages_only() {
        assert!(web_address("https://example.com/a").is_ok());
        for refused in ["file:///etc/hosts", "javascript:alert(1)", "example.com", ""] {
            assert!(web_address(refused).is_err(), "{refused:?} was taken");
        }
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn a_view_is_detached_when_the_last_mod_copy_showing_it_closes(cx: &mut gpui::TestAppContext) {
        use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};

        let context = cx.add_empty_window();
        context.update(|window, cx| {
            // Any object stands in for the view: the test window never touches it.
            // SAFETY: a plain allocation.
            let view: Retained<AnyObject> = unsafe { msg_send![class!(NSObject), new] };
            mac::attach("http://test/".into(), view, window, cx).unwrap();
        });
        mac::hold("http://test/");
        mac::hold("http://test/");
        mac::release("http://test/");
        assert!(mac::is_attached("http://test/"), "one mod copy still shows it");
        mac::release("http://test/");
        assert!(!mac::is_attached("http://test/"), "nothing shows it any more");
    }
}
