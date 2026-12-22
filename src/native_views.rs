//! Web pages as mod elements: macOS only, and off unless settings.json sets `native_views`.
//!
//! `native_web(url)` shows an http(s) page in a system web view. It is a [`gpui::NativeView`]: a platform
//! view GPUI composites beneath its own drawing, so popups and anything painted later cover it, and
//! it moves, clips and hides with its element. Its pixels never pass through GPUI's renderer.
//!
//! A page belongs to the mod copies that show it and is detached soon after the last of them closes. A mod
//! that reloads finds its page, with what was typed in it, still there, also in a tab out of sight.
//!
//! Two rules say what a page gets: [`route`] which addresses load in it, and which are handed to the
//! person's browser; [`PAGE_KEYS`] which keys it gets while it has the keyboard.

use gpui::AnyElement;
use herdr_shell::{
    ArgumentDescriptor, ArgumentSchema, COMPONENT_REGISTRY_API_VERSION, ComponentArgument, ComponentDescriptor,
    ComponentMaterializer, ComponentPayload, ComponentRegistry, ConstructorDescriptor, DEFAULT_COMPONENT_MODULE,
    FrozenComponentRegistry, MaterializeRequest,
};
use std::sync::Arc;

#[cfg(target_os = "macos")]
mod page;
mod route;

use route::{Place, Route, route};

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

/// The keys a page is always offered first, each with the AppKit action it has in a page that leaves
/// it: a web view takes no editing keys by itself, it expects them from an Edit menu.
///
/// Every other key bound in keys.json is Herdr's and never reaches the page: switching tabs and
/// panes works the same from a page as from a terminal. A person gives the page more of them with
/// `"terminal"` in the mod's section: `"mod:review": { "cmd-b": "terminal" }`. Keys nobody bound, plain
/// letters among them, are the page's.
#[cfg(any(target_os = "macos", test))]
const PAGE_KEYS: [(&str, Option<&str>); 7] = [
    ("cmd-a", Some("selectAll:")),
    ("cmd-x", Some("cut:")),
    ("cmd-c", Some("copy:")),
    ("cmd-v", Some("paste:")),
    ("cmd-z", Some("undo:")),
    ("cmd-shift-z", Some("redo:")),
    ("cmd-enter", None),
];

/// The key context around a page.
#[cfg(any(target_os = "macos", test))]
const PAGE_CONTEXT: &str = "WebPage";

/// Does an AppKit action in the page.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, PartialEq, gpui::Action)]
#[action(no_json)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct PageEdit(&'static str);

/// Binds [`PAGE_KEYS`] closer to the page than any section of keys.json, so they win there.
#[cfg(any(target_os = "macos", test))]
pub fn page_bindings() -> impl Iterator<Item = gpui::KeyBinding> {
    PAGE_KEYS.into_iter().map(|(keys, edit)| match edit {
        Some(selector) => gpui::KeyBinding::new(keys, PageEdit(selector), Some(PAGE_CONTEXT)),
        None => gpui::KeyBinding::new(keys, gpui::NoAction, Some(PAGE_CONTEXT)),
    })
}

/// Lets what keys.json binds act before the page sees the key.
#[cfg(target_os = "macos")]
fn reserve_shortcuts(page: &gpui::NativeView) {
    page.reserve_action::<herdr_shell::action::ShellAction>();
    page.reserve_action::<crate::keys::CommandBinding>();
    crate::macos::reserve_actions(page);
}

/// What gives the keyboard to the pages the mod copy drawn by `view` shows. Empty until they are attached,
/// which [`crate::mods::Request::PageAttached`] tells.
pub fn page_focus(view: gpui::EntityId, cx: &gpui::App) -> Vec<gpui::FocusHandle> {
    #[cfg(target_os = "macos")]
    return mac::page_focus(view, cx);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (view, cx);
        Vec::new()
    }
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

#[cfg(all(test, target_os = "macos"))]
pub(crate) use mac::is_attached;

#[cfg(target_os = "macos")]
mod mac {
    use super::{PAGE_CONTEXT, PageEdit};
    use gpui::{AnyElement, App, EntityId, Focusable as _, InteractiveElement as _, IntoElement as _, ParentElement as _, Refineable as _, Styled as _, div};
    use herdr_shell::MaterializeRequest;
    use objc2::{msg_send, rc::Retained, runtime::{AnyObject, Sel}};
    use std::{cell::RefCell, collections::BTreeMap, ffi::c_void, ptr::NonNull};

    /// One platform view and the mod copies that show it, by the view that draws each.
    #[derive(Clone)]
    pub(super) struct Slot {
        view: Retained<AnyObject>,
        native: gpui::NativeView,
        window: gpui::AnyWindowHandle,
        owners: Vec<EntityId>,
    }

    thread_local! {
        /// The attached pages by address: mod copies naming the same page share one view.
        static SLOTS: RefCell<BTreeMap<String, Slot>> = const { RefCell::new(BTreeMap::new()) };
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
        let owner = effects.view_id();
        let slot = request.with_window_app(|window, cx| {
            let slot = match attached(&url, window) {
                Some(slot) => slot,
                None => attach(url.clone(), open_page(&url)?, window, cx)?,
            };
            // Each mod copy showing the view holds it, once; its hold ends when the copy closes. A reload
            // does not end it: in a tab out of sight the new code draws, and could hold it, much later.
            let (held, copy) = (url.clone(), effects.clone());
            effects.replace(format!("native-view:{url}"), "", window, cx, move |cx| {
                if hold(&held, owner) {
                    copy.on_view_release(cx, move |cx| release(held, owner, cx));
                }
                crate::mods::request(crate::mods::Request::PageAttached);
                Box::new(|_| {})
            })?;
            Ok(slot)
        })?;
        let Slot { view, native, .. } = slot;
        Ok(wrapper
            .key_context(PAGE_CONTEXT)
            .on_action(move |PageEdit(selector): &PageEdit, _, _| {
                let selector = Sel::register(&std::ffi::CString::new(*selector).expect("a selector"));
                // SAFETY: a live view, and an action that takes its sender.
                let _: bool = unsafe { msg_send![&*view, tryToPerform: selector, with: std::ptr::null::<AnyObject>()] };
            })
            .child(native)
            .into_any_element())
    }

    pub(super) fn open_page(url: &str) -> anyhow::Result<Retained<AnyObject>> {
        // Tests run off the main thread, where there are no web views. Any object stands in for
        // one: the test window never touches it.
        if cfg!(test) {
            return Ok(objc2_foundation::NSString::from_str(url).into());
        }
        Ok(super::page::Page::open(url)?.into())
    }

    /// The view already attached to this window for `url`.
    fn attached(url: &str, window: &gpui::Window) -> Option<Slot> {
        SLOTS.with_borrow(|slots| slots.get(url).filter(|slot| slot.window == window.window_handle()).cloned())
    }

    /// Puts `view` in the window, hidden until its element is painted.
    pub(super) fn attach(url: String, view: Retained<AnyObject>, window: &mut gpui::Window, cx: &mut App) -> anyhow::Result<Slot> {
        let pointer = NonNull::new(Retained::as_ptr(&view) as *mut c_void).expect("a live view");
        // SAFETY: `view` is a live NSView in no view hierarchy; GPUI retains it and owns its place.
        let native = unsafe { gpui::NativeView::new(pointer, window, cx) }?;
        // Shown for the frame or two the view trails its element after a move or resize.
        native.set_background(crate::settings::color("background"), cx);
        super::reserve_shortcuts(&native);
        tracing::debug!("native view attached: {url}");
        let owners = SLOTS.with_borrow(|slots| slots.get(&url).map_or_else(Vec::new, |old| old.owners.clone()));
        let slot = Slot { view, native, window: window.window_handle(), owners };
        // A dropped page leaves its window, which can call back in here: never while SLOTS is borrowed.
        let old = SLOTS.with_borrow_mut(|slots| slots.insert(url, slot.clone()));
        drop(old);
        Ok(slot)
    }

    pub(super) fn page_focus(view: EntityId, cx: &App) -> Vec<gpui::FocusHandle> {
        SLOTS.with_borrow(|slots| slots.values().filter(|slot| slot.owners.contains(&view)).map(|slot| slot.native.focus_handle(cx)).collect())
    }

    /// Whether this is a new hold.
    pub(super) fn hold(url: &str, owner: EntityId) -> bool {
        SLOTS.with_borrow_mut(|slots| {
            let slot = slots.get_mut(url).filter(|slot| !slot.owners.contains(&owner));
            slot.map(|slot| slot.owners.push(owner)).is_some()
        })
    }

    /// How long a page nothing shows waits for its mod to be loaded again: Herdr starts all mods anew
    /// when their memory runs out.
    pub(super) const RELOAD: std::time::Duration = std::time::Duration::from_secs(2);

    /// Ends one hold. A page left without any is dropped after [`RELOAD`], and with it GPUI's handle,
    /// which takes the view out of the window.
    pub(super) fn release(url: String, owner: EntityId, cx: &mut App) {
        let unheld = SLOTS.with_borrow_mut(|slots| {
            slots.get_mut(&url).is_some_and(|slot| {
                slot.owners.retain(|held| *held != owner);
                slot.owners.is_empty()
            })
        });
        if !unheld {
            return;
        }
        cx.spawn(async move |cx| {
            cx.background_executor().timer(RELOAD).await;
            // Dropped outside the borrow, as in `attach`.
            let unheld = SLOTS.with_borrow_mut(|slots| {
                let unheld = slots.get(&url).is_some_and(|slot| slot.owners.is_empty());
                unheld.then(|| slots.remove(&url)).flatten()
            });
            if unheld.is_some() {
                tracing::debug!("native view detached: {url}");
            }
        })
        .detach();
    }

    #[cfg(test)]
    pub(crate) fn is_attached(url: &str) -> bool {
        SLOTS.with_borrow(|slots| slots.contains_key(url))
    }
}

#[cfg(test)]
mod tests {
    use super::{*, route::has_origin};
    use url::Url;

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
        assert_eq!(route("about:blank", Place::Page, false), Route::Load);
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

    /// GPUI offers a page every key but those whose first binding is Herdr's (`reserve_shortcuts`).
    #[gpui::test]
    fn herdrs_shortcuts_come_before_the_page_except_its_own_keys(cx: &mut gpui::TestAppContext) {
        let keys = r#"{
            "global": { "cmd-1": "tab.select:1", "cmd-j": "mod.open:ask", "cmd-b": "layout.toggle:sidebar", "cmd-alt-left": "pane.go:left",
                        "cmd-c": "terminal.copy", "cmd-enter": "pane.zoom", "cmd-shift-enter": "pane.zoom", "cmd-z": "pane.zoom" },
            "terminal": { "cmd-f": "terminal.search" },
            "mod:review": { "cmd-b": "terminal", "cmd-k": "app.help" }
        }"#;
        cx.update(|cx| crate::keys::install(crate::keys::parse(keys, cx).unwrap(), cx));
        let contexts = ["Herdr", "Mod mod=review", PAGE_CONTEXT].map(|context| gpui::KeyContext::parse(context).unwrap());
        let bound = |keys: &'static str| {
            let keymap = cx.update(|cx| cx.key_bindings());
            let (bindings, _) = keymap.borrow().bindings_for_input(&[gpui::Keystroke::parse(keys).unwrap()], &contexts);
            bindings.first().map(|binding| binding.action().boxed_clone())
        };
        for keys in ["cmd-1", "cmd-j", "cmd-alt-left", "cmd-shift-enter", "cmd-k"] {
            assert!(bound(keys).is_some_and(|action| action.as_any().is::<herdr_shell::action::ShellAction>()), "{keys} went to the page");
        }
        for (keys, edit) in PAGE_KEYS {
            let action = bound(keys).and_then(|action| action.as_any().downcast_ref::<PageEdit>().map(|edit| edit.0));
            assert_eq!(action, edit, "{keys}");
        }
        for keys in ["j", "shift-c", "enter", "escape", "cmd-enter", "cmd-f", "cmd-b"] {
            assert!(bound(keys).is_none(), "{keys} never reached the page");
        }
    }

    /// A view that looks at the attached pages as it goes, as AppKit and WebKit can make one do.
    #[cfg(target_os = "macos")]
    mod leaving {
        use objc2::{AnyThread as _, define_class, msg_send, rc::Retained, runtime::NSObject};

        define_class!(
            // SAFETY: NSObject has no subclassing requirements.
            #[unsafe(super(NSObject))]
            #[name = "HerdrLeavingView"]
            #[ivars = ()]
            pub struct LeavingView;
        );

        impl LeavingView {
            pub fn new() -> Retained<Self> {
                // SAFETY: NSObject's own initializer.
                unsafe { msg_send![super(Self::alloc().set_ivars(())), init] }
            }
        }

        impl Drop for LeavingView {
            fn drop(&mut self) {
                super::mac::is_attached("");
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn a_page_that_goes_may_look_at_the_others(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let owner = cx.new(|_| ()).entity_id();
        let cx = cx.add_empty_window();
        for _ in 0..2 {
            // The second takes the place of the first.
            cx.update(|window, cx| {
                mac::attach("http://leaving/".into(), leaving::LeavingView::new().into(), window, cx).unwrap();
            });
        }
        mac::hold("http://leaving/", owner);
        cx.update(|_, cx| mac::release("http://leaving/".into(), owner, cx));
        cx.executor().advance_clock(mac::RELOAD);
        cx.run_until_parked();
        assert!(!mac::is_attached("http://leaving/"));
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn a_view_is_detached_when_the_last_mod_copy_showing_it_closes(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let [first, second] = [(); 2].map(|()| cx.new(|_| ()).entity_id());
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            mac::attach("http://test/".into(), mac::open_page("http://test/").unwrap(), window, cx).unwrap();
        });
        mac::hold("http://test/", first);
        mac::hold("http://test/", second);
        let release = |owner, cx: &mut gpui::VisualTestContext| cx.update(|_, cx| mac::release("http://test/".into(), owner, cx));
        let wait = |cx: &mut gpui::VisualTestContext| {
            cx.executor().advance_clock(mac::RELOAD);
            cx.run_until_parked();
        };
        release(first, cx);
        wait(cx);
        assert!(mac::is_attached("http://test/"), "one mod copy still shows it");
        release(second, cx);
        mac::hold("http://test/", first);
        wait(cx);
        assert!(mac::is_attached("http://test/"), "the mod reloaded");
        release(first, cx);
        wait(cx);
        assert!(!mac::is_attached("http://test/"), "nothing shows it any more");
    }
}
