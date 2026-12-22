//! Web pages in real WebKit views, driven the way AppKit drives them. macOS only.
//! The window stays off screen and the app never becomes active.

/// The parts of the app the view uses.
#[cfg(target_os = "macos")]
mod settings {
    use std::sync::Mutex;

    pub static ORIGINS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    pub struct Settings {
        pub native_view_origins: Vec<String>,
    }

    pub fn get() -> Settings {
        Settings { native_view_origins: ORIGINS.lock().unwrap().clone() }
    }
}

#[cfg(target_os = "macos")]
mod links {
    use std::sync::Mutex;

    /// What would have opened in the person's browser.
    pub static OPENED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    pub enum Target {
        Url(String),
    }

    pub fn open(Target::Url(url): &Target) {
        OPENED.lock().unwrap().push(url.clone());
    }
}

#[cfg(target_os = "macos")]
mod mac;

fn main() {
    #[cfg(target_os = "macos")]
    mac::main();
}
