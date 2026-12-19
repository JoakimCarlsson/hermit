//! Window mode: a plain native top-level window built with the CEF Views framework.
//!
//! The delegate structs come from `wrap_*!` macros, which cannot carry doc
//! comments on the generated items, hence the module-level allow.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use cef::rc::Rc;
use cef::{
    BrowserSettings, BrowserView, BrowserViewDelegate, CefString, ImplBrowserViewDelegate,
    ImplPanel, ImplPanelDelegate, ImplViewDelegate, ImplWindow, ImplWindowDelegate, RuntimeStyle,
    Size, View, Window, WindowDelegate, WrapBrowserViewDelegate, WrapWindowDelegate,
    browser_view_create, window_create_top_level, wrap_browser_view_delegate, wrap_window_delegate,
};

use super::handlers;
use super::state;

wrap_browser_view_delegate! {
    pub struct HermitBrowserViewDelegate {}

    impl ViewDelegate {}

    impl BrowserViewDelegate {
        /// Uses the plain (non-Chrome-UI) runtime style for the page view.
        fn browser_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }
    }
}

wrap_window_delegate! {
    pub struct HermitWindowDelegate {
        browser_view: BrowserView,
        width: i32,
        height: i32,
    }

    impl ViewDelegate {
        /// Asks for the view size given on the command line.
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: self.width,
                height: self.height,
            }
        }
    }

    impl PanelDelegate {}

    impl WindowDelegate {
        /// Fills the new window with the browser view and shows it.
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window else { return };
            let mut view = View::from(&self.browser_view);
            window.add_child_view(Some(&mut view));
            window.set_title(Some(&CefString::from("hermit")));
            window.show();
            state::set_window(Some(window.clone()));
        }

        /// Forgets the window once it is gone.
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            state::set_window(None);
        }

        /// Uses the plain runtime style for the window.
        fn window_runtime_style(&self) -> RuntimeStyle {
            RuntimeStyle::ALLOY
        }

        /// Lets the window close.
        fn can_close(&self, _window: Option<&mut Window>) -> ::std::os::raw::c_int {
            1
        }
    }
}

/// Creates the browser view and its top-level window; call on the UI thread.
pub fn open_window(url: &str, width: u32, height: u32) {
    let mut client = handlers::new_client();
    let mut view_delegate = HermitBrowserViewDelegate::new();
    let settings = BrowserSettings::default();
    let browser_view = browser_view_create(
        Some(&mut client),
        Some(&CefString::from(url)),
        Some(&settings),
        None,
        None,
        Some(&mut view_delegate),
    );
    let Some(browser_view) = browser_view else {
        eprintln!("hermit: could not create the browser view");
        return;
    };
    let mut delegate = HermitWindowDelegate::new(
        browser_view,
        i32::try_from(width).unwrap_or(1280),
        i32::try_from(height).unwrap_or(800),
    );
    window_create_top_level(Some(&mut delegate));
}
