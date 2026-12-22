//! Which addresses a web page may show, and what becomes of the others.

use url::Url;

/// Where an address would be shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Place {
    /// The view itself.
    Page,
    /// A frame inside the page.
    Frame,
    /// A window of its own: `target="_blank"`, `window.open`.
    NewWindow,
}

/// What becomes of an address a page asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Route {
    Load,
    /// The person's default browser opens it.
    Browser,
    Refuse,
}

/// The view shows `origins` only. A link that leads elsewhere, and any new window, goes to the
/// person's browser if it is http(s); nothing else is ever launched. Frames load any web content,
/// as the page could show it without one. `about:blank` is where the view's own messages are shown.
pub(super) fn route(url: &str, place: Place, link: bool, origins: &[String]) -> Route {
    let Ok(url) = Url::parse(url) else { return Route::Refuse };
    let web = matches!(url.scheme(), "http" | "https");
    match place {
        Place::Page if web && origins.iter().any(|origin| has_origin(&url, origin)) => Route::Load,
        Place::Page if web && link => Route::Browser,
        Place::Page if url.as_str() == "about:blank" => Route::Load,
        Place::Frame if web || matches!(url.scheme(), "about" | "blob" | "data") => Route::Load,
        Place::NewWindow if web => Route::Browser,
        _ => Route::Refuse,
    }
}

/// Whether `url` is of `origin`: `https://host`, `http://host:3000`, or `http://host:*` for every port.
pub(super) fn has_origin(url: &Url, origin: &str) -> bool {
    let (origin, any_port) = origin.strip_suffix(":*").map_or((origin, false), |origin| (origin, true));
    Url::parse(origin).is_ok_and(|origin| {
        origin.scheme() == url.scheme()
            && origin.host() == url.host()
            && (any_port || origin.port_or_known_default() == url.port_or_known_default())
    })
}
