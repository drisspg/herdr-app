//! The web view behind `native_web`: a `WKWebView` that is its own delegate, so that a page behaves
//! as it would in a browser tab, within what [`super::route`] lets it reach.

use super::{Place, Route, route};
use block2::{Block, RcBlock};
use objc2::{
    DefinedClass as _, MainThreadMarker, MainThreadOnly, class, define_class, extern_class, msg_send,
    rc::Retained, sel,
    runtime::{AnyObject, Bool, NSObject},
};
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSEvent, NSResponder, NSTextField, NSView, NSWindow};
use objc2_foundation::{NSError, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLErrorCancelled, NSURLErrorDomain, NSURLErrorFailingURLErrorKey, NSURLRequest, NSUndoManager};
use std::{cell::{Cell, RefCell}, time::{Duration, Instant}};

#[link(name = "WebKit", kind = "framework")]
unsafe extern "C" {}

extern_class!(
    /// WebKit's view; what a page needs of it is sent as messages.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    pub(super) struct WKWebView;
);

/// `WKNavigationActionPolicy`.
const CANCEL: isize = 0;
const ALLOW: isize = 1;
/// `WKNavigationTypeLinkActivated`.
const LINK_ACTIVATED: isize = 0;

/// How long after a click or key press a page may still open the person's browser: as long as
/// browsers let a page act on one.
const ACTING: Duration = Duration::from_secs(5);

/// A page that crashes more often than this within a minute is not loaded again by itself.
const CRASHES: usize = 3;

pub(super) struct State {
    undo: Retained<NSUndoManager>,
    /// The address the view was opened for.
    address: Retained<NSURL>,
    /// Whether the view shows a page of its site, and not nothing or one of our messages.
    loaded: Cell<bool>,
    crashes: RefCell<Vec<Instant>>,
    /// The last click or key press in the page that has opened nothing yet.
    acted: Cell<Option<Instant>>,
    /// The dialog last shown for the page.
    dialog: RefCell<Option<Retained<NSAlert>>>,
}

define_class!(
    // SAFETY: WKWebView has no subclassing requirements beyond its designated initializer, and
    // the delegate methods below have the signatures WebKit declares.
    #[unsafe(super(WKWebView))]
    #[thread_kind = MainThreadOnly]
    #[name = "HerdrPage"]
    #[ivars = State]
    pub(super) struct Page;

    impl Page {
        /// Views use their window's undo history unless they have their own: with that, undoing in
        /// one page would take back what was typed in another.
        #[unsafe(method_id(undoManager))]
        fn undo_manager(&self) -> Option<Retained<NSUndoManager>> {
            Some(self.ivars().undo.clone())
        }

        #[unsafe(method(undo:))]
        fn undo(&self, _: Option<&AnyObject>) {
            if self.ivars().undo.canUndo() {
                self.ivars().undo.undo();
            }
        }

        #[unsafe(method(redo:))]
        fn redo(&self, _: Option<&AnyObject>) {
            if self.ivars().undo.canRedo() {
                self.ivars().undo.redo();
            }
        }
    }

    /// What the person does in the page. AppKit reports it here; nothing a script does arrives this way.
    impl Page {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.act();
            // SAFETY: WebKit's own handling of the same message, here and below.
            let _: () = unsafe { msg_send![super(self), mouseDown: event] };
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.act();
            let _: () = unsafe { msg_send![super(self), mouseUp: event] };
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.act();
            let _: () = unsafe { msg_send![super(self), otherMouseUp: event] };
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.act();
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        /// A key held with Command or Control.
        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            self.act();
            unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        /// The person may have chosen "Open Link" from it.
        #[unsafe(method(didCloseMenu:withEvent:))]
        fn menu_closed(&self, menu: &AnyObject, event: Option<&NSEvent>) {
            self.act();
            let _: () = unsafe { msg_send![super(self), didCloseMenu: menu, withEvent: event] };
        }
    }

    /// A page that is no longer in sight asks nothing.
    impl Page {
        #[unsafe(method(viewDidHide))]
        fn hidden(&self) {
            // SAFETY: WebKit's own handling of the same message, here and below.
            let _: () = unsafe { msg_send![super(self), viewDidHide] };
            self.leave();
        }

        #[unsafe(method(viewDidMoveToWindow))]
        fn moved(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidMoveToWindow] };
            if self.window().is_none() {
                self.leave();
            }
        }

        /// Ends the page's dialog as Cancel does, if one is open.
        #[unsafe(method(cancelDialog))]
        fn cancel_dialog(&self) {
            let Some(alert) = self.ivars().dialog.take() else { return };
            let sheet = alert.window();
            if let Some(window) = sheet.sheetParent() {
                window.endSheet_returnCode(&sheet, NSAlertSecondButtonReturn);
            }
        }
    }

    /// `WKNavigationDelegate`.
    impl Page {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_navigation(&self, _: &AnyObject, action: &AnyObject, decide: &Block<dyn Fn(isize)>) {
            // SAFETY: `action` is a WKNavigationAction; its target frame is nil for a new window.
            let (url, place, link) = unsafe {
                let frame: *mut AnyObject = msg_send![action, targetFrame];
                let place = if frame.is_null() {
                    Place::NewWindow
                } else if msg_send![frame, isMainFrame] {
                    Place::Page
                } else {
                    Place::Frame
                };
                let kind: isize = msg_send![action, navigationType];
                (requested(action), place, kind == LINK_ACTIVATED)
            };
            // WebKit asks for the new window next, which is where its link is opened.
            if place == Place::NewWindow {
                return decide.call((ALLOW,));
            }
            let route = route(&url, place, link, &crate::settings::get().native_view_origins);
            self.follow(&url, route);
            decide.call((if route == Route::Load { ALLOW } else { CANCEL },));
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn committed(&self, _: &AnyObject, _: Option<&AnyObject>) {
            // Our own messages are at about:blank.
            self.ivars().loaded.set(self.site_address().is_some());
        }

        /// A page that is there stays as it was, with what was typed in it. Without one WebKit leaves
        /// the view blank for good: a server on this machine is often only starting or restarting, so
        /// the view says what is wrong and asks again until it is there.
        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn unreachable(&self, _: &AnyObject, _: Option<&AnyObject>, error: &NSError) {
            // A refused or replaced navigation ends here too, and is no fault of the server's.
            // SAFETY: a constant of Foundation's.
            if *error.domain() != *unsafe { NSURLErrorDomain } || error.code() == NSURLErrorCancelled {
                return;
            }
            if self.ivars().loaded.get() {
                tracing::warn!("native_web: a link of the page failed: {}", error.localizedDescription());
                return;
            }
            // SAFETY: Foundation puts the NSURL that failed under this key.
            let Some(address) = error.userInfo().objectForKey(unsafe { NSURLErrorFailingURLErrorKey }).and_then(|url| url.downcast::<NSURL>().ok()) else { return };
            let host = address.host().map(|host| host.to_string()).unwrap_or_default();
            self.say(&format!("Can’t reach {}. {} Trying again…", html(&host), html(&error.localizedDescription().to_string())));
            // SAFETY: a plain message to a live view, which it keeps alive until then.
            let _: () = unsafe { msg_send![self, performSelector: sel!(retry:), withObject: &*address, afterDelay: 2.0f64] };
        }

        #[unsafe(method(retry:))]
        fn retry(&self, address: &NSURL) {
            // Its pane has closed.
            if self.window().is_none() {
                return;
            }
            self.load(address);
        }

        /// A crashed page is a blank view too. Loading a page that crashes every time would go on forever.
        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn crashed(&self, _: &AnyObject) {
            let address = self.site_address().unwrap_or_else(|| self.ivars().address.clone());
            self.ivars().loaded.set(false);
            let crashes = {
                let mut crashes = self.ivars().crashes.borrow_mut();
                crashes.retain(|at| at.elapsed() < Duration::from_secs(60));
                crashes.push(Instant::now());
                crashes.len()
            };
            if crashes > CRASHES {
                tracing::warn!("native_web: the page's process ended {crashes} times within a minute");
                let link = address.absoluteString().map(|address| address.to_string()).unwrap_or_default();
                return self.say(&format!("This page keeps crashing. <a href=\"{}\">Load it again</a>", html(&link)));
            }
            tracing::warn!("native_web: the page's process ended; loading it again");
            self.load(&address);
        }
    }

    /// `WKUIDelegate`.
    impl Page {
        /// A link or script asks for a new window: the page never gets one.
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn new_window(&self, _: &AnyObject, _: &AnyObject, action: &AnyObject, _: &AnyObject) -> *mut AnyObject {
            let url = requested(action);
            self.follow(&url, route(&url, Place::NewWindow, false, &[]));
            std::ptr::null_mut()
        }

        // Without these three WebKit answers a page's dialogs itself, at once, as if canceled.
        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn alert(&self, _: &AnyObject, message: &NSString, frame: &AnyObject, done: &Block<dyn Fn()>) {
            let done = done.copy();
            self.ask(message, frame, None, false, move |_| done.call(()));
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn confirm(&self, _: &AnyObject, message: &NSString, frame: &AnyObject, done: &Block<dyn Fn(Bool)>) {
            let done = done.copy();
            self.ask(message, frame, None, true, move |ok| done.call((Bool::new(ok),)));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn prompt(&self, _: &AnyObject, message: &NSString, text: Option<&NSString>, frame: &AnyObject, done: &Block<dyn Fn(*mut NSString)>) {
            let field = NSTextField::textFieldWithString(text.unwrap_or(&NSString::new()), self.mtm());
            field.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(260.0, 24.0)));
            let (done, typed) = (done.copy(), field.clone());
            self.ask(message, frame, Some(&field), true, move |ok| {
                let text = ok.then(|| typed.stringValue());
                done.call((text.as_deref().map_or(std::ptr::null_mut(), |text| std::ptr::from_ref(text).cast_mut()),));
            });
        }
    }
);

impl Page {
    /// A view loading `url`.
    pub(super) fn open(url: &str) -> anyhow::Result<Retained<Self>> {
        let mtm = MainThreadMarker::new().ok_or_else(|| anyhow::anyhow!("web views belong to the main thread"))?;
        let address = NSURL::URLWithString(&NSString::from_str(url)).ok_or_else(|| anyhow::anyhow!("not a URL: {url}"))?;
        let this = Self::alloc(mtm).set_ivars(State {
            undo: NSUndoManager::new(mtm),
            address: address.clone(),
            loaded: Cell::new(false),
            crashes: RefCell::default(),
            acted: Cell::new(None),
            dialog: RefCell::new(None),
        });
        // SAFETY: plain WebKit calls on the main thread. The view keeps weak references to its
        // delegates, so being its own does not keep it alive.
        unsafe {
            let configuration: Retained<AnyObject> = msg_send![class!(WKWebViewConfiguration), new];
            let preferences: Retained<AnyObject> = msg_send![&*configuration, preferences];
            // Only what the person does opens a window, and with it their browser.
            let _: () = msg_send![&*preferences, setJavaScriptCanOpenWindowsAutomatically: false];
            let page: Retained<Self> = msg_send![super(this), initWithFrame: NSRect::ZERO, configuration: &*configuration];
            let _: () = msg_send![&*page, setNavigationDelegate: &*page];
            let _: () = msg_send![&*page, setUIDelegate: &*page];
            // Pinch zooms the page, as in Safari (off by default in a bare web view).
            let _: () = msg_send![&*page, setAllowsMagnification: true];
            page.load(&address);
            Ok(page)
        }
    }

    fn load(&self, address: &NSURL) {
        // SAFETY: a plain message to a live view.
        let _: *mut AnyObject = unsafe { msg_send![self, loadRequest: &*NSURLRequest::requestWithURL(address)] };
    }

    /// Shows a message of ours in place of the page.
    fn say(&self, message: &str) {
        let page = format!("<meta name=color-scheme content='light dark'><body style='font: 13px -apple-system; padding: 16px'>{message}");
        // SAFETY: a plain message to a live view.
        let _: *mut AnyObject = unsafe { msg_send![self, loadHTMLString: &*NSString::from_str(&page), baseURL: None::<&NSURL>] };
    }

    /// The address of the page the view shows, if it is one of a site.
    fn site_address(&self) -> Option<Retained<NSURL>> {
        // SAFETY: a plain message to a live view.
        let address: Option<Retained<NSURL>> = unsafe { msg_send![self, URL] };
        address.filter(|address| address.scheme().is_some_and(|scheme| scheme.to_string().starts_with("http")))
    }

    fn act(&self) {
        self.ivars().acted.set(Some(Instant::now()));
    }

    /// Opens an address of the page where [`route`] says. A script can follow a link as well as the
    /// person can, so each click or key press opens the browser once, and nothing else does.
    fn follow(&self, url: &str, route: Route) {
        match route {
            Route::Load => {}
            Route::Browser if self.ivars().acted.take().is_some_and(|at| at.elapsed() < ACTING) => {
                crate::links::open(&crate::links::Target::Url(url.to_owned()));
            }
            Route::Browser | Route::Refuse => tracing::info!("native_web: refused to open {url}"),
        }
    }

    /// GPUI hides and removes the view in the middle of its own work, and ending a dialog makes AppKit
    /// call GPUI, so that waits for the next turn of the run loop.
    fn leave(&self) {
        if self.ivars().dialog.borrow().is_some() {
            // SAFETY: a plain message to a live view, which it keeps alive until then.
            let _: () = unsafe { msg_send![self, performSelector: sel!(cancelDialog), withObject: None::<&AnyObject>, afterDelay: 0.0f64] };
        }
    }

    /// Whether what the person types goes to the page.
    fn has_keyboard(&self, window: &NSWindow) -> bool {
        window.firstResponder().and_then(|holder| holder.downcast::<NSView>().ok()).is_some_and(|view| view.isDescendantOf(self))
    }

    /// Shows a page's dialog as a sheet on its window. `answer` gets whether OK ended it; the page's
    /// script waits until then, and WebKit requires that it is always called. A page out of sight, or
    /// behind another dialog, is answered at once as if canceled.
    fn ask(&self, message: &NSString, frame: &AnyObject, field: Option<&NSTextField>, cancel: bool, answer: impl Fn(bool) + 'static) {
        let Some(window) = self.window().filter(|window| !self.isHiddenOrHasHiddenAncestor() && window.attachedSheet().is_none()) else { return answer(false) };
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(&format!("{} says", site(frame))));
        alert.setInformativeText(message);
        let ok = alert.addButtonWithTitle(&NSString::from_str("OK"));
        if !self.has_keyboard(&window) {
            // The person is typing elsewhere, and their next Return is not meant for this.
            ok.setKeyEquivalent(&NSString::new());
        }
        if cancel {
            // AppKit gives a button of this name the Escape key.
            alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        }
        if let Some(field) = field {
            alert.setAccessoryView(Some(field));
            alert.window().setInitialFirstResponder(Some(field));
        }
        // Otherwise the app could not quit while it is open.
        alert.window().setPreventsApplicationTerminationWhenModal(false);
        let ended = RcBlock::new(move |button| answer(button == NSAlertFirstButtonReturn));
        alert.beginSheetModalForWindow_completionHandler(&window, Some(&ended));
        self.ivars().dialog.replace(Some(alert));
    }
}

/// Who a dialog is from: the host and port of the `WKFrameInfo` that asked for it.
fn site(frame: &AnyObject) -> String {
    // SAFETY: `frame` is a WKFrameInfo; its origin's port is 0 when it is the scheme's own.
    let (host, port): (Retained<NSString>, isize) = unsafe {
        let origin: Retained<AnyObject> = msg_send![frame, securityOrigin];
        (msg_send![&*origin, host], msg_send![&*origin, port])
    };
    match port {
        _ if host.is_empty() => "This page".into(),
        0 => host.to_string(),
        port => format!("{host}:{port}"),
    }
}

fn html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
}

/// The address a `WKNavigationAction` asks for.
fn requested(action: &AnyObject) -> String {
    // SAFETY: `action` is a WKNavigationAction, whose request is never nil.
    let request: Retained<NSURLRequest> = unsafe { msg_send![action, request] };
    request.URL().and_then(|url| url.absoluteString()).map(|url| url.to_string()).unwrap_or_default()
}
