//! Web pages as mod elements: macOS only, and off unless settings.json sets `native_views`.
//!
//! `native_web(url)` shows an http(s) page in a system web view. It is a [`gpui::NativeView`]: a platform
//! view GPUI composites beneath its own drawing, so popups and anything painted later cover it, and
//! it moves, clips and hides with its element. Its pixels never pass through GPUI's renderer.
//!
//! A page belongs to the mod copies that show it and is detached when the last of them closes.
//!
//! Which addresses load in the view, and which are handed to the person's browser, is one rule:
//! [`route`].

use gpui::AnyElement;
use herdr_shell::{
    ArgumentDescriptor, ArgumentSchema, COMPONENT_REGISTRY_API_VERSION, ComponentArgument, ComponentDescriptor,
    ComponentMaterializer, ComponentPayload, ComponentRegistry, ConstructorDescriptor, DEFAULT_COMPONENT_MODULE,
    FrozenComponentRegistry, MaterializeRequest,
};
use std::sync::Arc;
use url::Url;

#[cfg(target_os = "macos")]
mod page;

/// Whether a mod may show `url` here, and what to tell it when it may not. `origins` is what the person
/// allows, or None while native views are off.
fn admit(url: &str, origins: Option<&[String]>) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("native views are only supported on macOS".into());
    }
    let Some(origins) = origins else {
        return Err("native views are off: set \"native_views\": true in settings.json".into());
    };
    match route(url, Place::Page, false, origins) {
        Route::Load => Ok(()),
        _ => Err(format!("native_web may not show {url:?}: add its origin to \"native_view_origins\" in settings.json")),
    }
}

/// The origins the person lets pages come from, or None while native views are off. `herdr-app check`
/// loads a mod before any settings are applied, so it reads settings.json itself: a mod that uses
/// these passes its check exactly when it would run.
fn origins() -> Option<Vec<String>> {
    if crate::mods::checking() {
        let person = crate::settings::load_person().ok()?;
        return person.native_views.then_some(person.native_view_origins);
    }
    let settings = crate::settings::get();
    settings.native_views.then(|| settings.native_view_origins.clone())
}

/// Where an address would be shown.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// The view itself.
    Page,
    /// A frame inside the page.
    Frame,
    /// A window of its own: `target="_blank"`, `window.open`.
    NewWindow,
}

/// What becomes of an address a page asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Route {
    Load,
    /// The person's default browser opens it.
    Browser,
    Refuse,
}

/// The view shows `origins` only. A link that leads elsewhere, and any new window, goes to the
/// person's browser if it is http(s); nothing else is ever launched. Frames load any web content,
/// as the page could show it without one.
fn route(url: &str, place: Place, link: bool, origins: &[String]) -> Route {
    let Ok(url) = Url::parse(url) else { return Route::Refuse };
    let web = matches!(url.scheme(), "http" | "https");
    match place {
        Place::Page if web && origins.iter().any(|origin| has_origin(&url, origin)) => Route::Load,
        Place::Page if web && link => Route::Browser,
        Place::Frame if web || matches!(url.scheme(), "about" | "blob" | "data") => Route::Load,
        Place::NewWindow if web => Route::Browser,
        _ => Route::Refuse,
    }
}

/// Whether `url` is of `origin`: `https://host`, `http://host:3000`, or `http://host:*` for every port.
fn has_origin(url: &Url, origin: &str) -> bool {
    let (origin, any_port) = origin.strip_suffix(":*").map_or((origin, false), |origin| (origin, true));
    Url::parse(origin).is_ok_and(|origin| {
        origin.scheme() == url.scheme()
            && origin.host() == url.host()
            && (any_port || origin.port_or_known_default() == url.port_or_known_default())
    })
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
                        let Some(ComponentArgument::String(url)) = args.first() else { return Err("native_web needs a url".into()) };
                        admit(url, origins().as_deref())?;
                        Ok(ComponentPayload::new(url.clone()))
                    },
                )])
                .with_documentation(
                    "An http(s) page in a system web view, composited beneath Herdr's own drawing: popups cover it, and it takes its own pointer and keyboard input. macOS only; needs `native_views: true` in settings.json, and the page's origin in `native_view_origins`. Fills its parent unless sized.",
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
    use objc2::{rc::Retained, runtime::AnyObject};
    use std::{cell::RefCell, collections::HashMap, ffi::c_void, ptr::NonNull};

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
                None => attach(url.clone(), super::page::Page::open(&url)?.into(), window, cx)?,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_declares_the_element() {
        let types = herdr_shell::type_declarations(&components());
        assert!(types.contains("native_web"), "native_web is missing from the typings");
    }

    const LOCAL: &str = "http://127.0.0.1:43133/";

    fn strings(origins: &[&str]) -> Vec<String> {
        origins.iter().map(|origin| origin.to_string()).collect()
    }

    #[test]
    fn elements_are_refused_where_they_cannot_work_and_until_enabled() {
        let person = crate::settings::Person::default();
        // Off unless the person turns it on, and then for this machine only.
        assert!(!person.native_views);
        let origins = Some(&*person.native_view_origins);
        if cfg!(target_os = "macos") {
            assert_eq!(admit(LOCAL, origins), Ok(()));
            assert!(admit(LOCAL, None).unwrap_err().contains("native_views"));
            assert!(admit("https://example.com/", origins).unwrap_err().contains("native_view_origins"));
        } else {
            for origins in [None, origins] {
                assert!(admit(LOCAL, origins).unwrap_err().contains("macOS"));
            }
        }
    }

    #[test]
    fn an_origin_is_matched_whole() {
        let matches = |url: &str, origin: &str| has_origin(&Url::parse(url).unwrap(), origin);
        assert!(matches(LOCAL, "http://127.0.0.1:*"));
        assert!(matches(LOCAL, "http://127.0.0.1:43133"));
        assert!(matches("https://example.com/a?b#c", "https://example.com"));
        for (url, origin) in [
            (LOCAL, "http://127.0.0.1"),
            (LOCAL, "http://127.0.0.1:4313"),
            (LOCAL, "https://127.0.0.1:*"),
            ("http://127.0.0.1.evil.com:43133/", "http://127.0.0.1:*"),
            ("http://127.0.0.1:43133@evil.com/", "http://127.0.0.1:*"),
            ("https://sub.example.com/", "https://example.com"),
            (LOCAL, "*"),
            (LOCAL, ""),
        ] {
            assert!(!matches(url, origin), "{origin:?} let in {url}");
        }
    }

    #[test]
    fn a_page_stays_on_its_origins_and_opens_only_web_links_elsewhere() {
        let origins = strings(&["http://127.0.0.1:*"]);
        let route = |url, place, link| route(url, place, link, &origins);
        let github = "https://github.com/pytorch/pytorch/pull/1";

        assert_eq!(route(LOCAL, Place::Page, false), Route::Load);
        assert_eq!(route(LOCAL, Place::Page, true), Route::Load);
        assert_eq!(route(github, Place::Page, true), Route::Browser);
        assert_eq!(route(github, Place::Page, false), Route::Refuse, "a script or redirect is no click");
        assert_eq!(route(github, Place::NewWindow, false), Route::Browser);
        assert_eq!(route(LOCAL, Place::NewWindow, false), Route::Browser);
        assert_eq!(route("about:srcdoc", Place::Frame, false), Route::Load);
        assert_eq!(route(github, Place::Frame, false), Route::Load);

        for url in ["file:///etc/hosts", "javascript:alert(1)", "mailto:a@b.c", "ssh://host", "vscode://file/x", "blob:http://127.0.0.1/1", "example.com", ""] {
            for place in [Place::Page, Place::NewWindow] {
                assert_eq!(route(url, place, true), Route::Refuse, "{url:?} was taken in {place:?}");
            }
        }
        assert_eq!(route("vscode://file/x", Place::Frame, true), Route::Refuse);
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
