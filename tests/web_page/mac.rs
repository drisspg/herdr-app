#[path = "../../src/native_views/page.rs"]
mod page;
#[path = "../../src/native_views/route.rs"]
mod route;

use crate::{links::OPENED, settings::ORIGINS};
use objc2::{MainThreadMarker, MainThreadOnly as _, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSView, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest};
use page::Page;
use route::{Place, Route, route};
use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::TcpListener,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub fn main() {
    let tests: &[(&str, fn())] = &[
        ("a_frame_shows_another_allowed_origin", a_frame_shows_another_allowed_origin),
        ("a_script_cannot_leave_the_allowed_origins", a_script_cannot_leave_the_allowed_origins),
        ("an_address_that_cannot_be_reached_is_shown_once_it_can", an_address_that_cannot_be_reached_is_shown_once_it_can),
        ("a_dead_link_leaves_the_page_as_it_was", a_dead_link_leaves_the_page_as_it_was),
        ("a_crashed_page_is_loaded_again_unless_it_keeps_crashing", a_crashed_page_is_loaded_again_unless_it_keeps_crashing),
        ("a_crashed_page_waits_for_its_server", a_crashed_page_waits_for_its_server),
        ("a_dialog_of_a_hidden_page_is_canceled", a_dialog_of_a_hidden_page_is_canceled),
        ("a_dialog_ends_when_its_page_is_hidden_or_closed", a_dialog_ends_when_its_page_is_hidden_or_closed),
        ("a_dialog_lets_the_app_quit", a_dialog_lets_the_app_quit),
        ("return_answers_a_dialog_only_for_the_page_being_typed_in", return_answers_a_dialog_only_for_the_page_being_typed_in),
        ("only_a_click_or_key_opens_the_browser_and_only_once", only_a_click_or_key_opens_the_browser_and_only_once),
    ];
    let filter: Vec<String> = std::env::args().skip(1).filter(|arg| !arg.starts_with('-')).collect();
    let app = NSApplication::sharedApplication(mtm());
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    let mut failed = false;
    for (name, test) in tests.iter().filter(|(name, _)| filter.is_empty() || filter.iter().any(|part| name.contains(part.as_str()))) {
        let ok = std::panic::catch_unwind(test).is_ok();
        println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
        failed |= !ok;
    }
    std::process::exit(failed.into());
}

fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().unwrap()
}

/// Runs AppKit and WebKit until `done`. The limit is for a machine under load.
fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        run_for(Duration::from_millis(10));
    }
}

fn run_for(time: Duration) {
    let app = NSApplication::sharedApplication(mtm());
    let end = Instant::now() + time;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let until = NSDate::dateWithTimeIntervalSinceNow(left.as_secs_f64());
        // SAFETY: a constant of Foundation's.
        let mode = unsafe { NSDefaultRunLoopMode };
        if let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(NSEventMask::Any, Some(&until), mode, true) {
            app.sendEvent(&event);
        }
    }
}

/// A web server on this machine: one page at `/`, and a record of every path asked for.
struct Site {
    origin: String,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Site {
    fn new(page: &str) -> Self {
        Self::on(TcpListener::bind("127.0.0.1:0").unwrap(), page)
    }

    fn on(listener: TcpListener, page: &str) -> Self {
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (page, log) = (format!("<!doctype html><title>page</title>{page}"), asked.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (page, log) = (page.clone(), log.clone());
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(&stream).lines().map_while(Result::ok);
                    // Connections WebKit opens ahead of need ask for nothing.
                    let Some(path) = lines.next().and_then(|line| line.split(' ').nth(1).map(str::to_owned)) else { return };
                    lines.take_while(|line| !line.is_empty()).for_each(drop);
                    let body = if path == "/" { page.as_str() } else { "" };
                    log.lock().unwrap().push(path);
                    let _ = write!(&stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                });
            }
        });
        Self { origin, asked }
    }

    fn times(&self, path: &str) -> usize {
        self.asked.lock().unwrap().iter().filter(|asked| *asked == path).count()
    }
}

/// An address on this machine nothing answers at.
fn nobody() -> String {
    format!("http://{}", TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap())
}

/// A page in a pane: a view of the window, which Herdr hides with its tab.
struct Pane {
    window: Retained<NSWindow>,
    pane: Retained<NSView>,
    page: Retained<Page>,
}

impl Pane {
    /// Shows `url`, with only `origins` allowed.
    fn open(url: &str, origins: &[&str]) -> Self {
        *ORIGINS.lock().unwrap() = origins.iter().map(|origin| origin.to_string()).collect();
        OPENED.lock().unwrap().clear();
        let size = NSSize::new(600.0, 400.0);
        // SAFETY: Rust owns the window, so closing it must not release it too.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm()),
                NSRect::new(NSPoint::new(-10000.0, -10000.0), size),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        let bounds = NSRect::new(NSPoint::ZERO, size);
        let pane = NSView::initWithFrame(NSView::alloc(mtm()), bounds);
        let page = Page::open(url).unwrap();
        page.setFrame(bounds);
        // Off screen counts as hidden, and macOS suspends the process of a hidden page.
        // SAFETY: a setter of WebKit's own.
        let _: () = unsafe { msg_send![&*page, _setWindowOcclusionDetectionEnabled: false] };
        pane.addSubview(&page);
        window.contentView().unwrap().addSubview(&pane);
        window.orderBack(None);
        Self { window, pane, page }
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        self.page.removeFromSuperview();
        self.window.close();
    }
}

fn a_frame_shows_another_allowed_origin() {
    let framed = Site::new("<script>parent.postMessage('hello', '*')</script>");
    let site = Site::new(&format!("<script>onmessage = event => fetch('/' + event.data)</script><iframe src='{}'></iframe>", framed.origin));
    let _pane = Pane::open(&site.origin, &[&site.origin, &framed.origin]);
    wait("the frame talks to its page", || site.times("/hello") == 1);
}

fn a_script_cannot_leave_the_allowed_origins() {
    let other = Site::new("");
    let site = Site::new(&format!("<script>location = '{}'; setTimeout(() => fetch('/still-here'), 500)</script>", other.origin));
    let _pane = Pane::open(&site.origin, &[&site.origin]);
    wait("the page goes on", || site.times("/still-here") == 1);
    assert_eq!(other.times("/"), 0);
}

fn an_address_that_cannot_be_reached_is_shown_once_it_can() {
    let origin = nobody();
    let _pane = Pane::open(&origin, &[&origin]);
    run_for(Duration::from_millis(500));
    let site = Site::on(TcpListener::bind(origin.trim_start_matches("http://")).unwrap(), "");
    wait("it is asked for again", || site.times("/") == 1);
}

fn a_dead_link_leaves_the_page_as_it_was() {
    let dead = nobody();
    let site = Site::new(&format!("<a id=link href='{dead}'></a><script>fetch('/following').then(() => link.click()); onmousedown = () => fetch('/alive')</script>"));
    let pane = Pane::open(&site.origin, &[&site.origin, &dead]);
    wait("the page follows its link", || site.times("/following") == 1);
    run_for(Duration::from_secs(2));
    click(&pane, 300.0, 200.0);
    wait("the page still runs", || site.times("/alive") == 1);
    assert_eq!(site.times("/"), 1);
}

fn crash(pane: &Pane) {
    // SAFETY: WebKit's own name for the process of a page, which is no one else's.
    unsafe {
        let process: i32 = msg_send![&*pane.page, _webProcessIdentifier];
        assert!(process > 1);
        libc::kill(process, libc::SIGKILL);
    }
}

fn a_crashed_page_is_loaded_again_unless_it_keeps_crashing() {
    let site = Site::new("<script>fetch('/ran')</script>");
    let pane = Pane::open(&site.origin, &[&site.origin]);
    for times in 1..=4 {
        wait("the page runs", || site.times("/ran") == times);
        crash(&pane);
    }
    run_for(Duration::from_secs(3));
    assert_eq!(site.times("/ran"), 4, "it was loaded a fifth time");
    // What is shown instead has a way back.
    click(&pane, 200.0, 376.0);
    wait("the person loads it again", || site.times("/ran") == 5);
}

fn a_crashed_page_waits_for_its_server() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // The listener is closed after one page: what it sends says so.
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let served = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        BufReader::new(&stream).lines().map_while(Result::ok).take_while(|line| !line.is_empty()).for_each(drop);
        let _ = write!(&stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length: 2\r\n\r\nhi");
    });
    let pane = Pane::open(&origin, &[&origin]);
    wait("the page is served", || served.is_finished());
    // SAFETY: a plain message to a live view.
    wait("the page is shown", || !unsafe { msg_send![&*pane.page, isLoading] });
    crash(&pane);
    run_for(Duration::from_secs(1));
    let site = Site::on(TcpListener::bind(origin.trim_start_matches("http://")).unwrap(), "");
    wait("it is asked for again", || site.times("/") == 1);
}

/// Asks something a moment after it is told to, as a page whose tab has been left would.
const ASKS: &str = "<script>fetch('/ready'); addEventListener('hashchange', () => fetch('/' + confirm('Delete?')))</script>";

fn ask(site: &Site, pane: &Pane) {
    let address = NSURL::URLWithString(&NSString::from_str(&format!("{}/#ask", site.origin))).unwrap();
    // SAFETY: a plain message to a live view.
    let _: *mut AnyObject = unsafe { msg_send![&*pane.page, loadRequest: &*NSURLRequest::requestWithURL(&address)] };
}

fn a_dialog_of_a_hidden_page_is_canceled() {
    let site = Site::new(ASKS);
    let pane = Pane::open(&site.origin, &[&site.origin]);
    wait("the page runs", || site.times("/ready") == 1);
    pane.pane.setHidden(true);
    ask(&site, &pane);
    wait("the page has its answer", || site.times("/false") == 1 || pane.window.attachedSheet().is_some());
    assert!(pane.window.attachedSheet().is_none(), "it covered what the person was doing");
}

fn a_dialog_ends_when_its_page_is_hidden_or_closed() {
    let leave: [fn(&Pane); 2] = [|pane| pane.pane.setHidden(true), |pane| pane.page.removeFromSuperview()];
    for leave in leave {
        let site = Site::new(ASKS);
        let pane = Pane::open(&site.origin, &[&site.origin]);
        wait("the page runs", || site.times("/ready") == 1);
        ask(&site, &pane);
        wait("the dialog", || pane.window.attachedSheet().is_some());
        leave(&pane);
        wait("the page has its answer", || site.times("/false") == 1);
        assert!(pane.window.attachedSheet().is_none());
    }
}

fn a_dialog_lets_the_app_quit() {
    let site = Site::new(ASKS);
    let pane = Pane::open(&site.origin, &[&site.origin]);
    wait("the page runs", || site.times("/ready") == 1);
    ask(&site, &pane);
    wait("the dialog", || pane.window.attachedSheet().is_some());
    assert!(!pane.window.attachedSheet().unwrap().preventsApplicationTerminationWhenModal());
}

fn return_answers_a_dialog_only_for_the_page_being_typed_in() {
    for typing in [true, false] {
        let site = Site::new(ASKS);
        let pane = Pane::open(&site.origin, &[&site.origin]);
        wait("the page runs", || site.times("/ready") == 1);
        pane.window.makeFirstResponder(typing.then_some(&*pane.page));
        ask(&site, &pane);
        wait("the dialog", || pane.window.attachedSheet().is_some());
        // Return presses the default button.
        let dialog = pane.window.attachedSheet().unwrap();
        // SAFETY: a plain message to a live window.
        let default: Option<Retained<AnyObject>> = unsafe { msg_send![&*dialog, defaultButtonCell] };
        assert_eq!(default.is_some(), typing);
    }
}

fn key(window: &NSWindow, characters: &str, code: u16) -> Retained<NSEvent> {
    let characters = NSString::from_str(characters);
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0, window.windowNumber(), None, &characters, &characters, false, code,
    )
    .unwrap()
}

/// Clicks at a place in the window, from its lower left, as AppKit delivers a click.
fn click(pane: &Pane, x: f64, y: f64) {
    for (kind, pressure) in [(NSEventType::LeftMouseDown, 1.0), (NSEventType::LeftMouseUp, 0.0)] {
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind, NSPoint::new(x, y), NSEventModifierFlags::empty(), 0.0, pane.window.windowNumber(), None, 0, 1, pressure,
        )
        .unwrap();
        match kind {
            NSEventType::LeftMouseDown => pane.page.mouseDown(&event),
            _ => pane.page.mouseUp(&event),
        }
    }
}

fn only_a_click_or_key_opens_the_browser_and_only_once() {
    let opened = || OPENED.lock().unwrap().len();
    // The page follows its link by itself, and three times for each click on it.
    for target in ["", "target=_blank"] {
        let site = Site::new(&format!(
            "<a id=link {target} href='https://example.com/' style='position: fixed; inset: 0'>out</a>
            <script>
                const follow = () => {{ link.click(); link.focus(); fetch('/followed') }};
                onclick = event => {{ if (event.isTrusted) {{ setTimeout(follow, 100); setTimeout(follow, 200) }} }};
                setTimeout(follow, 100);
            </script>"
        ));
        let pane = Pane::open(&site.origin, &[&site.origin]);
        wait("the page follows its link", || site.times("/followed") == 1);
        run_for(Duration::from_millis(500));
        assert_eq!(opened(), 0, "no one clicked");
        click(&pane, 300.0, 200.0);
        wait("the page follows its link again", || site.times("/followed") == 3);
        run_for(Duration::from_millis(500));
        assert_eq!(opened(), 1);
        // Return on a focused link is as good as a click.
        pane.window.makeFirstResponder(Some(&pane.page));
        pane.page.keyDown(&key(&pane.window, "\r", 36));
        wait("the key opens it", || opened() == 2);
    }
}
