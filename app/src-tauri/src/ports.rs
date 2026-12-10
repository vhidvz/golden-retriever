//! The ports the purchase flow needs from the shell.
//!
//! The flow itself lives in [`crate::purchase`] without a Tauri handle or a window, so a test
//! can drive it end to end (D-020). Opening the payment page is the one thing it must ask the
//! shell for; a test records what would have been opened instead.

use url::Url;

/// Opens a web page in the person's browser.
pub trait Opener: Send + Sync {
    fn open_url(&self, url: &Url) -> Result<(), String>;
}

/// The shell's opener, around the app handle and the opener plugin.
pub struct AppOpener {
    app: tauri::AppHandle,
}

impl AppOpener {
    pub fn new(app: tauri::AppHandle) -> AppOpener {
        AppOpener { app }
    }
}

impl Opener for AppOpener {
    fn open_url(&self, url: &Url) -> Result<(), String> {
        use tauri_plugin_opener::OpenerExt;
        self.app.opener().open_url(url.as_str(), None::<&str>).map_err(|e| e.to_string())
    }
}

/// A test opener that records every page the flow would open, in order.
#[cfg(test)]
pub(crate) struct TestOpener {
    opened: std::sync::Mutex<Vec<Url>>,
}

#[cfg(test)]
impl TestOpener {
    pub(crate) fn new() -> TestOpener {
        TestOpener { opened: std::sync::Mutex::new(Vec::new()) }
    }

    pub(crate) fn opened(&self) -> Vec<Url> {
        self.opened.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

#[cfg(test)]
impl Opener for TestOpener {
    fn open_url(&self, url: &Url) -> Result<(), String> {
        self.opened.lock().unwrap_or_else(|p| p.into_inner()).push(url.clone());
        Ok(())
    }
}
