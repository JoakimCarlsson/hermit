//! Things the embedder does to a page beyond navigation and input: dropping files on it, fixing a misspelt word and fetching a picture.

use std::cell::RefCell;
use std::rc::Rc;

use cef::rc::Rc as _;
use cef::{
    CefString, DownloadImageCallback, DragOperationsMask, Image, ImplBinaryValue, ImplBrowserHost,
    ImplDownloadImageCallback, ImplDragData, ImplImage, MouseEvent, WrapDownloadImageCallback,
    drag_data_create, wrap_download_image_callback,
};

use super::listener::PageId;
use super::pages::with_host;

/// Drops the files at `paths` on `page` at `x`, `y` in device-independent pixels, as a drag from a file manager ending there does.
pub fn drop_files(page: PageId, x: i32, y: i32, paths: &[String]) {
    let Some(data) = drag_data_create() else {
        return;
    };
    for path in paths {
        let name = std::path::Path::new(path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        data.add_file(
            Some(&CefString::from(path.as_str())),
            Some(&CefString::from(name.as_str())),
        );
    }
    let mut data = data;
    let event = MouseEvent { x, y, modifiers: 0 };
    with_host(page, |host| {
        host.drag_target_drag_enter(Some(&mut data), Some(&event), copy_operation());
        host.drag_target_drag_over(Some(&event), copy_operation());
    });
    super::post_later(SETTLE_MS, move || finish_drop(page, x, y));
}

/// How long a drop waits after the drag entered, in milliseconds, so the page has answered whether it accepts it.
const SETTLE_MS: i64 = 80;

/// The drag operation a drop of files asks for.
fn copy_operation() -> DragOperationsMask {
    DragOperationsMask::from(cef::sys::cef_drag_operations_mask_t(1))
}

/// Lets go of the drag over `page` at `x`, `y`, once the page has had time to answer it.
fn finish_drop(page: PageId, x: i32, y: i32) {
    let event = MouseEvent { x, y, modifiers: 0 };
    with_host(page, |host| {
        host.drag_target_drag_over(Some(&event), copy_operation());
        host.drag_target_drop(Some(&event));
    });
}

/// Puts `word` in place of the misspelt word under the caret of `page`.
pub fn replace_misspelling(page: PageId, word: &str) {
    with_host(page, |host| {
        host.replace_misspelling(Some(&CefString::from(word)));
    });
}

/// The closure that waits for a picture, shared with the engine's callback.
type Pending = Rc<RefCell<Option<Box<dyn FnOnce(Option<Vec<u8>>)>>>>;

wrap_download_image_callback! {
    struct ImageDone {
        done: Pending,
    }

    impl DownloadImageCallback {
        /// Hands the picture, as a PNG file's bytes, to the closure waiting for it.
        fn on_download_image_finished(
            &self,
            _image_url: Option<&CefString>,
            _http_status_code: ::std::os::raw::c_int,
            image: Option<&mut Image>,
        ) {
            let Some(done) = self.done.borrow_mut().take() else { return };
            done(image.and_then(|image| png_of(image)));
        }
    }
}

/// The bytes of `image` as a PNG file at its own size.
fn png_of(image: &Image) -> Option<Vec<u8>> {
    let (mut width, mut height) = (0, 0);
    let data = image.as_png(1.0, 1, Some(&mut width), Some(&mut height))?;
    let mut bytes = vec![0u8; data.size()];
    let copied = data.data(Some(&mut bytes), 0);
    bytes.truncate(copied);
    (!bytes.is_empty()).then_some(bytes)
}

/// Fetches the picture at `url` through the engine, which sends the cookies of `page`, and hands it as the bytes of a PNG file to `done`; `None` when it could not be fetched or decoded.
pub fn fetch_image(page: PageId, url: &str, done: impl FnOnce(Option<Vec<u8>>) + 'static) {
    let pending: Pending = Rc::new(RefCell::new(Some(Box::new(done))));
    let mut callback = ImageDone::new(Rc::clone(&pending));
    let started = with_host(page, |host| {
        host.download_image(Some(&CefString::from(url)), 0, 0, 0, Some(&mut callback));
    });
    if started.is_none()
        && let Some(done) = pending.borrow_mut().take()
    {
        done(None);
    }
}
