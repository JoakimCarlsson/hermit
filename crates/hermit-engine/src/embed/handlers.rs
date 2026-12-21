//! The CEF handlers for what a page asks of its embedder: JavaScript dialogs, file choosers, downloads and permissions.
//!
//! Each handler carries the page id of its browser and forwards to that page's
//! listener. The structs come from `wrap_*!` macros, which cannot carry doc
//! comments on the generated items, hence the module-level allow.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use std::cell::Cell;
use std::path::PathBuf;

use cef::rc::Rc;
use cef::{
    BeforeDownloadCallback, Browser, CefString, CefStringList, DialogHandler, DownloadHandler,
    DownloadItem, DownloadItemCallback, FileDialogCallback, FileDialogMode, Frame,
    ImplBeforeDownloadCallback, ImplDialogHandler, ImplDownloadHandler, ImplDownloadItem,
    ImplJsdialogHandler, ImplPermissionHandler, JsdialogCallback, JsdialogHandler, JsdialogType,
    MediaAccessCallback, PermissionHandler, PermissionPromptCallback, PermissionRequestResult,
    WrapDialogHandler, WrapDownloadHandler, WrapJsdialogHandler, WrapPermissionHandler,
    wrap_dialog_handler, wrap_download_handler, wrap_jsdialog_handler, wrap_permission_handler,
};

use super::downloads::{self, DownloadDecision, DownloadStart, DownloadState, DownloadStatus};
use super::listener::PageId;
use super::pages;
use super::prompts::{
    DialogReply, FileDialog, FileDialogKind, FileReply, JsDialog, JsDialogKind, PermissionKind,
    PermissionReply, PermissionRequest, kinds_of_media, kinds_of_prompt,
};

thread_local! {
    /// The number of the next permission question that has no number from the engine.
    static NEXT_MEDIA_QUESTION: Cell<u64> = const { Cell::new(1) };
}

/// The strings of an optional CEF list.
fn strings_of(list: Option<&mut CefStringList>) -> Vec<String> {
    list.map(|list| list.clone().into_iter().collect())
        .unwrap_or_default()
}

/// The text of an optional CEF string.
fn text_of(value: Option<&CefString>) -> String {
    value.map(ToString::to_string).unwrap_or_default()
}

wrap_jsdialog_handler! {
    pub struct EmbedJsDialogs {
        page: PageId,
    }

    impl JsdialogHandler {
        /// Hands the dialog to the embedder, which answers it now or later; the page stays stopped until it does.
        fn on_jsdialog(
            &self,
            _browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            dialog_type: JsdialogType,
            message_text: Option<&CefString>,
            default_prompt_text: Option<&CefString>,
            callback: Option<&mut JsdialogCallback>,
            _suppress_message: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            use cef::ImplJsdialogCallback;
            let Some(callback) = callback else { return 0 };
            let kind = if dialog_type == JsdialogType::CONFIRM {
                JsDialogKind::Confirm
            } else if dialog_type == JsdialogType::PROMPT {
                JsDialogKind::Prompt
            } else {
                JsDialogKind::Alert
            };
            let dialog = JsDialog {
                kind,
                message: text_of(message_text),
                default_text: text_of(default_prompt_text),
                origin: text_of(origin_url),
                reply: DialogReply(callback.clone()),
            };
            let handled = pages::listener_of(self.page)
                .is_some_and(|listener| listener.on_dialog(self.page, dialog));
            if !handled {
                callback.cont(0, Some(&CefString::from("")));
            }
            1
        }

        /// Lets the embedder keep the page at a `beforeunload` prompt, or let it go.
        fn on_before_unload_dialog(
            &self,
            _browser: Option<&mut Browser>,
            _message_text: Option<&CefString>,
            is_reload: ::std::os::raw::c_int,
            callback: Option<&mut JsdialogCallback>,
        ) -> ::std::os::raw::c_int {
            use cef::ImplJsdialogCallback;
            let Some(callback) = callback else { return 0 };
            let leave = pages::listener_of(self.page)
                .is_none_or(|listener| listener.on_leave_prompt(self.page, is_reload != 0));
            callback.cont(i32::from(leave), Some(&CefString::from("")));
            1
        }

        /// Tells the embedder the open dialog ended without an answer.
        fn on_reset_dialog_state(&self, _browser: Option<&mut Browser>) {
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_dialog_reset(self.page);
            }
        }
    }
}

wrap_dialog_handler! {
    pub struct EmbedFileDialogs {
        page: PageId,
    }

    impl DialogHandler {
        /// Hands the chooser to the embedder, which answers it now or later.
        fn on_file_dialog(
            &self,
            _browser: Option<&mut Browser>,
            mode: FileDialogMode,
            title: Option<&CefString>,
            default_file_path: Option<&CefString>,
            accept_filters: Option<&mut CefStringList>,
            accept_extensions: Option<&mut CefStringList>,
            _accept_descriptions: Option<&mut CefStringList>,
            callback: Option<&mut FileDialogCallback>,
        ) -> ::std::os::raw::c_int {
            use cef::ImplFileDialogCallback;
            let Some(callback) = callback else { return 0 };
            let kind = if mode == FileDialogMode::OPEN_MULTIPLE {
                FileDialogKind::OpenMultiple
            } else if mode == FileDialogMode::OPEN_FOLDER {
                FileDialogKind::Folder
            } else if mode == FileDialogMode::SAVE {
                FileDialogKind::Save
            } else {
                FileDialogKind::Open
            };
            let mut accept = strings_of(accept_filters);
            accept.extend(strings_of(accept_extensions));
            let dialog = FileDialog {
                kind,
                title: text_of(title),
                default_path: text_of(default_file_path),
                accept,
                reply: FileReply(callback.clone()),
            };
            let handled = pages::listener_of(self.page)
                .is_some_and(|listener| listener.on_file_dialog(self.page, dialog));
            if !handled {
                callback.cancel();
            }
            1
        }
    }
}

/// Reads a download item into what the embedder is told when it starts.
fn start_of(item: &DownloadItem, suggested_name: Option<&CefString>) -> DownloadStart {
    DownloadStart {
        id: item.id(),
        url: CefString::from(&item.url()).to_string(),
        suggested_name: text_of(suggested_name),
        mime_type: CefString::from(&item.mime_type()).to_string(),
        total: u64::try_from(item.total_bytes()).unwrap_or(0),
    }
}

/// Reads a download item into how far it got.
fn status_of(item: &DownloadItem) -> DownloadStatus {
    let state = if item.is_complete() != 0 {
        DownloadState::Complete
    } else if item.is_canceled() != 0 {
        DownloadState::Cancelled
    } else if item.is_interrupted() != 0 {
        DownloadState::Interrupted
    } else {
        DownloadState::Running
    };
    DownloadStatus {
        id: item.id(),
        state,
        received: u64::try_from(item.received_bytes()).unwrap_or(0),
        total: u64::try_from(item.total_bytes()).unwrap_or(0),
        path: PathBuf::from(CefString::from(&item.full_path()).to_string()),
    }
}

wrap_download_handler! {
    pub struct EmbedDownloads {
        page: PageId,
    }

    impl DownloadHandler {
        /// Lets every download start; the embedder decides in `on_before_download`.
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> ::std::os::raw::c_int {
            1
        }

        /// Asks the embedder where to save the download, or to refuse it.
        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> ::std::os::raw::c_int {
            let (Some(item), Some(callback)) = (download_item, callback) else { return 0 };
            let start = start_of(item, suggested_name);
            let decision = pages::listener_of(self.page).map_or(DownloadDecision::Cancel, |listener| {
                listener.on_download_start(self.page, &start)
            });
            match decision {
                DownloadDecision::Save(path) => {
                    callback.cont(Some(&CefString::from(path.to_string_lossy().as_ref())), 0);
                    1
                }
                DownloadDecision::Cancel => 0,
            }
        }

        /// Reports how far a download got.
        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>,
        ) {
            let Some(item) = download_item else { return };
            let status = status_of(item);
            if let Some(callback) = callback {
                downloads::track(status.id, callback.clone(), status.state == DownloadState::Running);
            }
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_download_status(self.page, &status);
            }
        }
    }
}

wrap_permission_handler! {
    pub struct EmbedPermissions {
        page: PageId,
    }

    impl PermissionHandler {
        /// Asks the embedder about the camera or the microphone; sharing the screen is refused.
        fn on_request_media_access_permission(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> ::std::os::raw::c_int {
            use cef::ImplMediaAccessCallback;
            let Some(callback) = callback else { return 0 };
            let kinds = kinds_of_media(requested_permissions);
            if kinds.is_empty() || kinds.contains(&PermissionKind::ScreenShare) {
                callback.cancel();
                return 1;
            }
            let id = NEXT_MEDIA_QUESTION.with(|next| {
                let id = next.get();
                next.set(id + 1);
                (1 << 63) | id
            });
            let request = PermissionRequest {
                id,
                origin: text_of(requesting_origin),
                kinds,
                reply: PermissionReply::media(callback.clone(), requested_permissions),
            };
            let handled = pages::listener_of(self.page)
                .is_some_and(|listener| listener.on_permission_request(self.page, request));
            if !handled {
                callback.cancel();
            }
            1
        }

        /// Asks the embedder about any other permission.
        fn on_show_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            prompt_id: u64,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> ::std::os::raw::c_int {
            use cef::ImplPermissionPromptCallback;
            let Some(callback) = callback else { return 0 };
            let request = PermissionRequest {
                id: prompt_id,
                origin: text_of(requesting_origin),
                kinds: kinds_of_prompt(requested_permissions),
                reply: PermissionReply::prompt(callback.clone()),
            };
            let handled = pages::listener_of(self.page)
                .is_some_and(|listener| listener.on_permission_request(self.page, request));
            if !handled {
                callback.cont(PermissionRequestResult::DENY);
            }
            1
        }

        /// Tells the embedder a question is no longer open.
        fn on_dismiss_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            prompt_id: u64,
            _result: PermissionRequestResult,
        ) {
            if let Some(listener) = pages::listener_of(self.page) {
                listener.on_permission_dismissed(self.page, prompt_id);
            }
        }
    }
}
