//! The CEF client of an embedded browser: render, display, load, life span and DevTools handlers.
//!
//! Each handler carries the page id of its browser and forwards to that page's
//! listener. The structs come from `wrap_*!` macros, which cannot carry doc
//! comments on the generated items, hence the module-level allow.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use cef::rc::Rc;
use cef::{
    Browser, BrowserSettings, CefString, Client, ContextMenuHandler, ContextMenuParams, CursorInfo,
    CursorType, DevToolsMessageObserver, DictionaryValue, DisplayHandler, Errorcode, Frame,
    ImplClient, ImplContextMenuHandler, ImplDevToolsMessageObserver, ImplDisplayHandler, ImplFrame,
    ImplLifeSpanHandler, ImplLoadHandler, ImplMenuModel, ImplPrintDialogCallback, ImplPrintHandler,
    ImplRenderHandler, LifeSpanHandler, LoadHandler, MenuModel, PaintElementType, PopupFeatures,
    PrintDialogCallback, PrintHandler, Rect, RenderHandler, ScreenInfo, TransitionType, WindowInfo,
    WindowOpenDisposition, WrapClient, WrapContextMenuHandler, WrapDevToolsMessageObserver,
    WrapDisplayHandler, WrapLifeSpanHandler, WrapLoadHandler, WrapPrintHandler, WrapRenderHandler,
    wrap_client, wrap_context_menu_handler, wrap_dev_tools_message_observer, wrap_display_handler,
    wrap_life_span_handler, wrap_load_handler, wrap_print_handler, wrap_render_handler,
};

use cef::{
    AudioHandler, AudioParameters, FindHandler, ImplAudioHandler, ImplFindHandler,
    ImplRequestHandler, LogSeverity, Range, RequestHandler, ResourceRequestHandler,
    TerminationStatus, UnresponsiveProcessCallback, WrapAudioHandler, WrapFindHandler,
    WrapRequestHandler, wrap_audio_handler, wrap_find_handler, wrap_request_handler,
};

use super::handlers::{EmbedDownloads, EmbedFileDialogs, EmbedJsDialogs, EmbedPermissions};
use super::listener::{
    DirtyRect, FindResult, LoadError, LoadingState, PageId, Termination, TerminationKind, ViewRect,
};
use super::network::{self, EmbedBlocking, EmbedSealed};
use super::pages;
use super::windows::{
    CertificateProblem, CertificateReply, ContextMenuInfo, Navigation, NewWindow, NewWindowChoice,
    NewWindowKind, certificate_error_name, unix_seconds,
};
use crate::host::handlers::{NativeCursor, css_cursor, no_parent_window};
use cef::{
    Callback, CefStringList, ContextMenuMediaType, DialogHandler, DownloadHandler, ImplBinaryValue,
    ImplBrowser, ImplContextMenuParams, ImplRequest, ImplSslinfo, ImplX509CertPrincipal,
    ImplX509Certificate, JsdialogHandler, PermissionHandler, Request, Sslinfo, X509CertPrincipal,
};

/// Converts the dirty rectangles of a paint to unsigned ones clamped to the picture.
fn dirty_rects(rects: Option<&[Rect]>, width: u32, height: u32) -> Vec<DirtyRect> {
    let clamp = |value: i32, limit: u32| u32::try_from(value.max(0)).unwrap_or(0).min(limit);
    rects
        .unwrap_or_default()
        .iter()
        .filter_map(|rect| {
            let left = clamp(rect.x, width);
            let top = clamp(rect.y, height);
            let right = clamp(rect.x.saturating_add(rect.width), width);
            let bottom = clamp(rect.y.saturating_add(rect.height), height);
            (right > left && bottom > top).then_some(DirtyRect {
                x: left,
                y: top,
                width: right - left,
                height: bottom - top,
            })
        })
        .collect()
}

wrap_render_handler! {
    pub struct EmbedRender {
        page: PageId,
    }

    impl RenderHandler {
        /// Reports the size of the view the embedder chose.
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            let (Some(rect), Some(view)) = (rect, pages::view_of(self.page)) else { return };
            *rect = Rect {
                x: 0,
                y: 0,
                width: i32::try_from(view.width).unwrap_or(i32::MAX),
                height: i32::try_from(view.height).unwrap_or(i32::MAX),
            };
        }

        /// Reports a screen that matches the view and the embedder's scale factor.
        fn screen_info(
            &self,
            _browser: Option<&mut Browser>,
            screen_info: Option<&mut ScreenInfo>,
        ) -> ::std::os::raw::c_int {
            let (Some(info), Some(view)) = (screen_info, pages::view_of(self.page)) else {
                return 0;
            };
            let area = Rect {
                x: 0,
                y: 0,
                width: i32::try_from(view.width).unwrap_or(i32::MAX),
                height: i32::try_from(view.height).unwrap_or(i32::MAX),
            };
            info.device_scale_factor = view.scale;
            info.depth = 24;
            info.depth_per_component = 8;
            info.rect = area.clone();
            info.available_rect = area;
            1
        }

        /// Hands a painted view to the listener.
        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            dirty: Option<&[Rect]>,
            buffer: *const u8,
            width: ::std::os::raw::c_int,
            height: ::std::os::raw::c_int,
        ) {
            if type_ != PaintElementType::VIEW || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let (width, height) = (width as u32, height as u32);
            let length = width as usize * height as usize * 4;
            let pixels = unsafe { std::slice::from_raw_parts(buffer, length) };
            let rects = dirty_rects(dirty, width, height);
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_paint(self.page, pixels, width, height, &rects);
            }
        }

        /// Reports where the characters under composition are, so the embedder can place its candidate window.
        fn on_ime_composition_range_changed(
            &self,
            _browser: Option<&mut Browser>,
            _selected_range: Option<&Range>,
            character_bounds: Option<&[Rect]>,
        ) {
            let Some(listener) = pages::listener_of(self.page) else { return };
            let bounds: Vec<ViewRect> = character_bounds
                .unwrap_or_default()
                .iter()
                .map(|rect| ViewRect {
                    x: rect.x,
                    y: rect.y,
                    width: rect.width,
                    height: rect.height,
                })
                .collect();
            listener.on_composition_bounds(self.page, &bounds);
        }
    }
}

wrap_display_handler! {
    pub struct EmbedDisplay {
        page: PageId,
    }

    impl DisplayHandler {
        /// Reports main-frame address changes.
        fn on_address_change(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            let is_main = frame.is_some_and(|frame| frame.is_main() == 1);
            let (true, Some(url), Some(listener)) = (is_main, url, pages::listener_of(self.page))
            else {
                return;
            };
            listener.on_address(self.page, &url.to_string());
        }

        /// Reports title changes.
        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let (Some(title), Some(listener)) = (title, pages::listener_of(self.page)) else {
                return;
            };
            listener.on_title(self.page, &title.to_string());
        }

        /// Reports cursor changes; the embedder draws the cursor.
        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: NativeCursor,
            type_: CursorType,
            _custom_cursor_info: Option<&CursorInfo>,
        ) -> ::std::os::raw::c_int {
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_cursor(self.page, css_cursor(*type_.as_ref()));
            }
            1
        }

        /// Reports the text of a tooltip and keeps the engine from drawing its own.
        fn on_tooltip(
            &self,
            _browser: Option<&mut Browser>,
            text: Option<&mut CefString>,
        ) -> ::std::os::raw::c_int {
            let Some(listener) = pages::listener_of(self.page) else { return 0 };
            let (x, y) = pages::pointer_of(self.page);
            let shown = text.map(|text| text.to_string()).unwrap_or_default();
            listener.on_tooltip(self.page, &shown, x, y);
            1
        }

        /// Reports the address under the pointer.
        fn on_status_message(&self, _browser: Option<&mut Browser>, value: Option<&CefString>) {
            if let Some(listener) = pages::listener_of(self.page) {
                let url = value.map(ToString::to_string).unwrap_or_default();
                listener.on_hovered_link(self.page, &url);
            }
        }

        /// Reports an element entering or leaving fullscreen.
        fn on_fullscreen_mode_change(
            &self,
            _browser: Option<&mut Browser>,
            fullscreen: ::std::os::raw::c_int,
        ) {
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_fullscreen(self.page, fullscreen == 1);
            }
        }

        /// Hands a console message to the listener, which may consume it.
        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            _level: LogSeverity,
            message: Option<&CefString>,
            source: Option<&CefString>,
            line: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let Some(listener) = pages::listener_of(self.page) else { return 0 };
            let message = message.map(ToString::to_string).unwrap_or_default();
            let source = source.map(ToString::to_string).unwrap_or_default();
            i32::from(listener.on_console(self.page, &message, &source, line))
        }
    }
}

wrap_load_handler! {
    pub struct EmbedLoads {
        page: PageId,
    }

    impl LoadHandler {
        /// Reports whether a load is under way and what the history allows.
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: ::std::os::raw::c_int,
            can_go_back: ::std::os::raw::c_int,
            can_go_forward: ::std::os::raw::c_int,
        ) {
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_loading_state(
                    self.page,
                    LoadingState {
                        loading: is_loading == 1,
                        can_go_back: can_go_back == 1,
                        can_go_forward: can_go_forward == 1,
                    },
                );
            }
        }

        /// Reports that the main frame started loading.
        fn on_load_start(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _transition_type: TransitionType,
        ) {
            let Some(frame) = frame else { return };
            if let Some(browser) = browser.as_deref() {
                network::inject_cosmetics(browser, frame);
            }
            pages::apply_zoom(self.page);
            if frame.is_main() != 1 {
                return;
            }
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_load_start(self.page, &CefString::from(&frame.url()).to_string());
            }
        }

        /// Reports that the main frame finished loading.
        fn on_load_end(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            http_status_code: ::std::os::raw::c_int,
        ) {
            pages::apply_zoom(self.page);
            if !frame.is_some_and(|frame| frame.is_main() == 1) {
                return;
            }
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_load_end(self.page, http_status_code);
            }
        }

        /// Reports that the main frame could not load an address.
        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            if !frame.is_some_and(|frame| frame.is_main() == 1) {
                return;
            }
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_load_error(
                    self.page,
                    &LoadError {
                        url: failed_url.map(ToString::to_string).unwrap_or_default(),
                        code: *error_code.as_ref() as i32,
                        text: error_text.map(ToString::to_string).unwrap_or_default(),
                    },
                );
            }
        }
    }
}

wrap_life_span_handler! {
    pub struct EmbedLifeSpan {
        page: PageId,
    }

    impl LifeSpanHandler {
        /// Asks the embedder whether a new window opens; when it does the popup is made as a windowless browser that keeps its opener.
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            user_gesture: ::std::os::raw::c_int,
            popup_features: Option<&PopupFeatures>,
            window_info: Option<&mut WindowInfo>,
            client: Option<&mut Option<Client>>,
            settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let Some(listener) = pages::listener_of(self.page) else { return 1 };
            let size_of = |set: i32, value: i32| {
                (set != 0).then(|| u32::try_from(value).ok()).flatten().filter(|v| *v > 0)
            };
            let window = NewWindow {
                url: target_url.map(ToString::to_string).unwrap_or_default(),
                kind: if target_disposition == WindowOpenDisposition::NEW_POPUP {
                    NewWindowKind::Popup
                } else {
                    NewWindowKind::Tab
                },
                user_gesture: user_gesture != 0,
                width: popup_features.and_then(|f| size_of(f.width_set, f.width)),
                height: popup_features.and_then(|f| size_of(f.height_set, f.height)),
            };
            let NewWindowChoice::Open { page, listener: popup } = listener.on_new_window(self.page, &window) else {
                return 1;
            };
            let size = (window.width.unwrap_or(800), window.height.unwrap_or(600));
            let (Some(window_info), Some(client), Some(settings)) = (window_info, client, settings) else {
                return 1;
            };
            let Some((made, frame_rate)) = pages::register_popup(self.page, page, popup, size) else {
                return 1;
            };
            *window_info = WindowInfo::default().set_as_windowless(no_parent_window());
            *client = Some(made);
            settings.windowless_frame_rate = frame_rate;
            0
        }

        /// Records the browser CEF created.
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                pages::attach(self.page, browser);
            }
        }

        /// Forgets the browser and reports it closed.
        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            pages::detach(self.page);
        }
    }
}

wrap_context_menu_handler! {
    pub struct EmbedContextMenu {
        page: PageId,
    }

    impl ContextMenuHandler {
        /// Tells the embedder what is under the pointer and empties the menu: a windowless browser has no window to show it in; the page still gets its `contextmenu` event.
        fn on_before_context_menu(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            if let Some(model) = model {
                model.clear();
            }
            let (Some(params), Some(listener)) = (params, pages::listener_of(self.page)) else {
                return;
            };
            let types = params.type_flags().as_ref().0;
            let edits = params.edit_state_flags().as_ref().0;
            let mut suggestions = CefStringList::new();
            params.dictionary_suggestions(Some(&mut suggestions));
            let info = ContextMenuInfo {
                x: params.xcoord(),
                y: params.ycoord(),
                link_url: CefString::from(&params.link_url()).to_string(),
                source_url: CefString::from(&params.source_url()).to_string(),
                is_image: params.media_type() == ContextMenuMediaType::IMAGE
                    || params.has_image_contents() != 0,
                selection_text: CefString::from(&params.selection_text()).to_string(),
                editable: types & 32 != 0,
                can_cut: edits & 4 != 0,
                can_copy: edits & 8 != 0,
                can_paste: edits & 16 != 0,
                misspelled: CefString::from(&params.misspelled_word()).to_string(),
                suggestions: suggestions.into_iter().collect(),
                can_back: browser.as_ref().is_some_and(|b| b.can_go_back() != 0),
                can_forward: browser.as_ref().is_some_and(|b| b.can_go_forward() != 0),
            };
            listener.on_context_menu(self.page, &info);
        }
    }
}

wrap_print_handler! {
    pub struct EmbedPrint;

    impl PrintHandler {
        /// Cancels every print dialog: a windowless browser has no window for
        /// the preview, and `window.print()` would block the renderer for good.
        fn on_print_dialog(
            &self,
            _browser: Option<&mut Browser>,
            _has_selection: ::std::os::raw::c_int,
            callback: Option<&mut PrintDialogCallback>,
        ) -> ::std::os::raw::c_int {
            if let Some(callback) = callback {
                callback.cancel();
            }
            1
        }
    }
}

wrap_dev_tools_message_observer! {
    pub struct EmbedDevTools {
        page: PageId,
    }

    impl DevToolsMessageObserver {
        /// Forwards every DevTools protocol message to the listener.
        fn on_dev_tools_message(
            &self,
            _browser: Option<&mut Browser>,
            message: Option<&[u8]>,
        ) -> ::std::os::raw::c_int {
            if let (Some(message), Some(listener)) = (message, pages::listener_of(self.page)) {
                listener.on_devtools_message(self.page, message);
            }
            1
        }
    }
}

wrap_find_handler! {
    pub struct EmbedFind {
        page: PageId,
    }

    impl FindHandler {
        /// Reports the count and the marked match of a search.
        fn on_find_result(
            &self,
            _browser: Option<&mut Browser>,
            _identifier: ::std::os::raw::c_int,
            count: ::std::os::raw::c_int,
            _selection_rect: Option<&Rect>,
            active_match_ordinal: ::std::os::raw::c_int,
            final_update: ::std::os::raw::c_int,
        ) {
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_find_result(
                    self.page,
                    &FindResult {
                        active: u32::try_from(active_match_ordinal).unwrap_or(0),
                        total: u32::try_from(count).unwrap_or(0),
                        last: final_update == 1,
                    },
                );
            }
        }
    }
}

wrap_request_handler! {
    pub struct EmbedRequests {
        page: PageId,
        resources: ResourceRequestHandler,
        sealed: bool,
    }

    impl RequestHandler {
        /// Routes the requests of a sealed browser through the sealed filter, and those of any other through the ad blocker while one is on.
        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            (self.sealed || network::blocker().is_some()).then(|| self.resources.clone())
        }

        /// Lets the embedder stop a navigation, such as to a blocked scheme.
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            user_gesture: ::std::os::raw::c_int,
            is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let (Some(frame), Some(request)) = (frame, request) else { return 0 };
            let transition = request.transition_type();
            let navigation = Navigation {
                url: CefString::from(&request.url()).to_string(),
                main_frame: frame.is_main() == 1,
                from_page: user_gesture != 0
                    || !(transition == TransitionType::EXPLICIT
                        || transition == TransitionType::RELOAD),
                redirect: is_redirect != 0,
            };
            let allowed = pages::listener_of(self.page)
                .is_none_or(|listener| listener.on_navigation(self.page, &navigation));
            i32::from(!allowed)
        }

        /// Asks the embedder about a site whose certificate is not trusted; the load waits for the answer.
        fn on_certificate_error(
            &self,
            _browser: Option<&mut Browser>,
            cert_error: Errorcode,
            request_url: Option<&CefString>,
            ssl_info: Option<&mut Sslinfo>,
            callback: Option<&mut Callback>,
        ) -> ::std::os::raw::c_int {
            let Some(callback) = callback else { return 0 };
            let code = *cert_error.as_ref() as i32;
            let certificate = ssl_info.and_then(|info| info.x509_certificate());
            let name_of = |principal: Option<X509CertPrincipal>| {
                principal
                    .map(|principal| CefString::from(&principal.display_name()).to_string())
                    .unwrap_or_default()
            };
            let der = certificate
                .as_ref()
                .and_then(|certificate| certificate.derencoded())
                .map(|value| {
                    let mut bytes = Vec::new();
                    value.data(Some(&mut bytes), 0);
                    bytes
                })
                .unwrap_or_default();
            let problem = CertificateProblem {
                url: request_url.map(ToString::to_string).unwrap_or_default(),
                code,
                name: certificate_error_name(code).to_string(),
                subject: name_of(certificate.as_ref().and_then(|c| c.subject())),
                issuer: name_of(certificate.as_ref().and_then(|c| c.issuer())),
                der,
                expires: certificate
                    .as_ref()
                    .and_then(|c| unix_seconds(c.valid_expiry().val)),
                reply: CertificateReply(callback.clone()),
            };
            let handled = pages::listener_of(self.page)
                .is_some_and(|listener| listener.on_certificate_error(self.page, problem));
            i32::from(handled)
        }

        /// Reports a renderer that ended without the page asking for it.
        fn on_render_process_terminated(
            &self,
            _browser: Option<&mut Browser>,
            status: TerminationStatus,
            error_code: ::std::os::raw::c_int,
            error_string: Option<&CefString>,
        ) {
            let kind = match status {
                TerminationStatus::PROCESS_WAS_KILLED => TerminationKind::Killed,
                TerminationStatus::PROCESS_CRASHED => TerminationKind::Crashed,
                TerminationStatus::PROCESS_OOM => TerminationKind::OutOfMemory,
                TerminationStatus::LAUNCH_FAILED => TerminationKind::LaunchFailed,
                TerminationStatus::INTEGRITY_FAILURE => TerminationKind::IntegrityFailure,
                _ => TerminationKind::Abnormal,
            };
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_terminated(
                    self.page,
                    &Termination {
                        kind,
                        code: error_code,
                        text: error_string.map(ToString::to_string).unwrap_or_default(),
                    },
                );
            }
        }

        /// Reports a renderer that stopped answering and lets CEF go on waiting for it.
        fn on_render_process_unresponsive(
            &self,
            _browser: Option<&mut Browser>,
            _callback: Option<&mut UnresponsiveProcessCallback>,
        ) -> ::std::os::raw::c_int {
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_responsive(self.page, false);
            }
            0
        }

        /// Reports a renderer that answers again.
        fn on_render_process_responsive(&self, _browser: Option<&mut Browser>) {
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_responsive(self.page, true);
            }
        }
    }
}

wrap_audio_handler! {
    pub struct EmbedAudio {
        page: PageId,
    }

    impl AudioHandler {
        /// Takes the sound for the embedder, which mutes it, with the engine's default format.
        fn audio_parameters(
            &self,
            _browser: Option<&mut Browser>,
            _params: Option<&mut AudioParameters>,
        ) -> ::std::os::raw::c_int {
            1
        }

        /// Reports that the page makes sound.
        fn on_audio_stream_started(
            &self,
            _browser: Option<&mut Browser>,
            _params: Option<&AudioParameters>,
            _channels: ::std::os::raw::c_int,
        ) {
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_audio(self.page, true);
            }
        }

        /// Reports that the page went quiet.
        fn on_audio_stream_stopped(&self, _browser: Option<&mut Browser>) {
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_audio(self.page, false);
            }
        }
    }
}

/// The handlers of one browser's client, kept together so the client takes a single argument.
#[derive(Clone)]
pub struct Handlers {
    /// Paints the browser and answers its geometry.
    render: RenderHandler,
    /// Hears titles, addresses, cursors, tooltips and the like.
    display: DisplayHandler,
    /// Hears loads start, end and fail.
    load: LoadHandler,
    /// Hears popups and closes.
    life_span: LifeSpanHandler,
    /// Answers the context menu.
    context_menu: ContextMenuHandler,
    /// Answers printing.
    print: PrintHandler,
    /// Hears the results of a search.
    find: FindHandler,
    /// Hears about requests and terminated renderers.
    request: RequestHandler,
    /// Hears audio streams, when the embedder asked for them.
    audio: Option<AudioHandler>,
    /// Hears JavaScript dialogs and `beforeunload` prompts.
    js_dialogs: JsdialogHandler,
    /// Hears file choosers.
    file_dialogs: DialogHandler,
    /// Hears downloads.
    downloads: DownloadHandler,
    /// Hears permission questions.
    permissions: PermissionHandler,
}

wrap_client! {
    pub struct EmbedClient {
        handlers: Handlers,
    }

    impl Client {
        /// Returns the render handler.
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.handlers.render.clone())
        }

        /// Returns the display handler.
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.handlers.display.clone())
        }

        /// Returns the load handler.
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.handlers.load.clone())
        }

        /// Returns the life-span handler.
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.handlers.life_span.clone())
        }

        /// Returns the context menu handler.
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(self.handlers.context_menu.clone())
        }

        /// Returns the print handler.
        fn print_handler(&self) -> Option<PrintHandler> {
            Some(self.handlers.print.clone())
        }

        /// Returns the find handler.
        fn find_handler(&self) -> Option<FindHandler> {
            Some(self.handlers.find.clone())
        }

        /// Returns the request handler.
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.handlers.request.clone())
        }

        /// Returns the audio handler, when the embedder asked for audio events.
        fn audio_handler(&self) -> Option<AudioHandler> {
            self.handlers.audio.clone()
        }

        /// Returns the JavaScript dialog handler.
        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            Some(self.handlers.js_dialogs.clone())
        }

        /// Returns the file chooser handler.
        fn dialog_handler(&self) -> Option<DialogHandler> {
            Some(self.handlers.file_dialogs.clone())
        }

        /// Returns the download handler.
        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(self.handlers.downloads.clone())
        }

        /// Returns the permission handler.
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(self.handlers.permissions.clone())
        }
    }
}

/// Builds the client of the browser for `page`; `audio_events` installs the audio handler and `sealed` holds its requests to the sealed filter in place of the ad blocker.
pub(super) fn new_client(page: PageId, audio_events: bool, sealed: bool) -> Client {
    let resources = if sealed {
        EmbedSealed::new()
    } else {
        EmbedBlocking::new()
    };
    EmbedClient::new(Handlers {
        render: EmbedRender::new(page),
        display: EmbedDisplay::new(page),
        load: EmbedLoads::new(page),
        life_span: EmbedLifeSpan::new(page),
        context_menu: EmbedContextMenu::new(page),
        print: EmbedPrint::new(),
        find: EmbedFind::new(page),
        request: EmbedRequests::new(page, resources, sealed),
        audio: audio_events.then(|| EmbedAudio::new(page)),
        js_dialogs: EmbedJsDialogs::new(page),
        file_dialogs: EmbedFileDialogs::new(page),
        downloads: EmbedDownloads::new(page),
        permissions: EmbedPermissions::new(page),
    })
}

/// Builds the DevTools message observer of the browser for `page`.
pub(super) fn new_devtools_observer(page: PageId) -> DevToolsMessageObserver {
    EmbedDevTools::new(page)
}
