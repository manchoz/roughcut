//! macOS `'aevt'`/`'odoc'` AppleEvent document-open hook (`AGENTS.md` §3.4).

use std::path::PathBuf;
use std::sync::mpsc;

#[cfg(target_os = "macos")]
mod imp {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, define_class, msg_send, sel, AnyThread, MainThreadMarker};
    use objc2_foundation::{
        NSAppleEventDescriptor, NSAppleEventManager, NSObject, NSObjectProtocol, NSString, NSURL,
    };
    use std::path::PathBuf;
    use std::sync::{mpsc, Mutex, OnceLock};

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    const NS_MODAL_RESPONSE_OK: isize = 1;

    const K_CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
    const K_AE_OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
    const KEY_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
    const TYPE_FILE_URL: u32 = u32::from_be_bytes(*b"furl");

    static OPEN_TX: OnceLock<Mutex<Option<mpsc::Sender<PathBuf>>>> = OnceLock::new();
    static REPAINT_CTX: OnceLock<Mutex<Option<egui::Context>>> = OnceLock::new();
    static HANDLER_PTR: OnceLock<usize> = OnceLock::new();

    define_class!(
        // SAFETY:
        // - Superclass `NSObject` has no special subclassing invariants.
        // - `OpenDocumentsHandler` has no custom `Drop` implementation.
        #[unsafe(super(NSObject))]
        #[name = "RoughCutOpenDocumentsHandler"]
        #[ivars = ()]
        struct OpenDocumentsHandler;

        impl OpenDocumentsHandler {
            #[unsafe(method(handleOpenDocumentsEvent:withReplyEvent:))]
            fn handle_open_documents(
                &self,
                event: Option<&NSAppleEventDescriptor>,
                _reply_event: Option<&NSAppleEventDescriptor>,
            ) {
                if let Some(event) = event {
                    handle_apple_event(event);
                }
            }
        }

        unsafe impl NSObjectProtocol for OpenDocumentsHandler {}
    );

    impl OpenDocumentsHandler {
        fn new() -> Retained<Self> {
            let this = Self::alloc().set_ivars(());
            // SAFETY: Standard `-[NSObject init]` on freshly allocated subclass instance.
            unsafe { msg_send![super(this), init] }
        }
    }

    fn register_apple_event_handler() {
        // Only register with `NSAppleEventManager` when running on the macOS main thread.
        if MainThreadMarker::new().is_none() {
            return;
        }

        let handler_ptr = *HANDLER_PTR.get_or_init(|| {
            let handler = OpenDocumentsHandler::new();
            Retained::into_raw(handler) as usize
        });
        // SAFETY: `HANDLER_PTR` is initialized once on the main thread via `Retained::into_raw`
        // and remains valid for the lifetime of the process.
        let handler = unsafe { &*(handler_ptr as *const OpenDocumentsHandler) };
        let manager = NSAppleEventManager::sharedAppleEventManager();
        let selector = sel!(handleOpenDocumentsEvent:withReplyEvent:);
        // SAFETY: `handler` implements `handleOpenDocumentsEvent:withReplyEvent:` with the
        // two-object signature expected by `NSAppleEventManager`, and `HANDLER_PTR` keeps
        // the single retained instance alive for the lifetime of the process.
        unsafe {
            let _: () = msg_send![
                &*manager,
                setEventHandler: handler,
                andSelector: selector,
                forEventClass: K_CORE_EVENT_CLASS,
                andEventID: K_AE_OPEN_DOCUMENTS
            ];
        }
    }

    pub fn install_open_documents_handler(tx: mpsc::Sender<PathBuf>) {
        let cell = OPEN_TX.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = cell.lock() {
            *guard = Some(tx);
        }

        register_apple_event_handler();
    }

    pub fn set_repaint_context(ctx: egui::Context) {
        let cell = REPAINT_CTX.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = cell.lock() {
            *guard = Some(ctx);
        }

        register_apple_event_handler();
    }

    fn handle_apple_event(event: &NSAppleEventDescriptor) {
        // SAFETY: `paramDescriptorForKeyword:` is the standard Cocoa selector on `NSAppleEventDescriptor`
        // accepting a 4-byte `AEKeyword` (`KEY_DIRECT_OBJECT`).
        let direct: Option<Retained<NSAppleEventDescriptor>> =
            unsafe { msg_send![event, paramDescriptorForKeyword: KEY_DIRECT_OBJECT] };
        let Some(direct_desc) = direct.or_else(|| {
            // SAFETY: Fallback to `descriptorForKeyword:` for non-AppleEvent record payloads.
            unsafe { msg_send![event, descriptorForKeyword: KEY_DIRECT_OBJECT] }
        }) else {
            return;
        };

        let mut paths = Vec::new();
        let count = direct_desc.numberOfItems();
        if count > 0 {
            for idx in 1..=count {
                if let Some(item) = direct_desc.descriptorAtIndex(idx) {
                    if let Some(path) = extract_file_url_path(&item) {
                        paths.push(path);
                    }
                }
            }
        } else if let Some(path) = extract_file_url_path(&direct_desc) {
            paths.push(path);
        }

        if paths.is_empty() {
            return;
        }

        if let Some(cell) = OPEN_TX.get() {
            if let Ok(guard) = cell.lock() {
                if let Some(tx) = guard.as_ref() {
                    for path in paths {
                        let _ = tx.send(path);
                    }
                }
            }
        }

        if let Some(cell) = REPAINT_CTX.get() {
            if let Ok(guard) = cell.lock() {
                if let Some(ctx) = guard.as_ref() {
                    ctx.request_repaint();
                }
            }
        }
    }

    fn extract_file_url_path(desc: &NSAppleEventDescriptor) -> Option<PathBuf> {
        // SAFETY: `coerceToDescriptorType:` accepts a 4-byte `DescType` (`TYPE_FILE_URL`).
        let coerced: Option<Retained<NSAppleEventDescriptor>> =
            unsafe { msg_send![desc, coerceToDescriptorType: TYPE_FILE_URL] };
        let url_desc = coerced.as_deref().unwrap_or(desc);

        let url = url_desc
            .fileURLValue()
            .or_else(|| url_desc.stringValue().and_then(|s| NSURL::URLWithString(&s)))?;

        let path_ns = url.path()?;
        let path_str = path_ns.to_string();
        if path_str.is_empty() {
            None
        } else {
            Some(PathBuf::from(path_str))
        }
    }

    define_class!(
        // SAFETY:
        // - Superclass `NSObject` has no special subclassing invariants.
        // - `OpenPanelDelegate` has no custom `Drop` implementation.
        #[unsafe(super(NSObject))]
        #[name = "RoughCutOpenPanelDelegate"]
        #[ivars = ()]
        struct OpenPanelDelegate;

        impl OpenPanelDelegate {
            #[unsafe(method(panel:shouldEnableURL:))]
            fn panel_should_enable_url(
                &self,
                _sender: &AnyObject,
                url: Option<&NSURL>,
            ) -> Bool {
                let Some(url) = url else {
                    return Bool::NO;
                };
                let Some(path_ns) = url.path() else {
                    return Bool::NO;
                };
                let path_str = path_ns.to_string();
                if path_str.is_empty() {
                    return Bool::NO;
                }
                let path = PathBuf::from(path_str);
                let is_dir = url.hasDirectoryPath() || path.is_dir();
                Bool::new(crate::platform::is_selectable_session_path(&path, is_dir))
            }
        }

        unsafe impl NSObjectProtocol for OpenPanelDelegate {}
    );

    impl OpenPanelDelegate {
        fn new() -> Retained<Self> {
            let this = Self::alloc().set_ivars(());
            // SAFETY: Standard `-[NSObject init]` on freshly allocated subclass instance.
            unsafe { msg_send![super(this), init] }
        }
    }

    pub fn pick_session_path() -> Option<PathBuf> {
        let _mtm = MainThreadMarker::new()?;
        let panel_cls = class!(NSOpenPanel);
        // SAFETY: `+[NSOpenPanel openPanel]` is invoked on the main thread and returns a retained panel.
        let panel: Retained<AnyObject> = unsafe { msg_send![panel_cls, openPanel] };
        let title = NSString::from_str("Open Session");
        let message =
            NSString::from_str("Select a .wav, .rf64, .wv, .mka, .tp7 bundle, or stem folder");
        let delegate = OpenPanelDelegate::new();
        let nil_delegate: Option<&AnyObject> = None;

        // SAFETY: Standard AppKit `NSOpenPanel`/`NSSavePanel` selectors invoked on the main thread;
        // `delegate` stays retained across `runModal` and is cleared before drop.
        let response: isize = unsafe {
            let _: () = msg_send![&*panel, setCanChooseFiles: Bool::YES];
            let _: () = msg_send![&*panel, setCanChooseDirectories: Bool::YES];
            let _: () = msg_send![&*panel, setAllowsMultipleSelection: Bool::NO];
            let _: () = msg_send![&*panel, setTreatsFilePackagesAsDirectories: Bool::NO];
            let _: () = msg_send![&*panel, setShowsHiddenFiles: Bool::YES];
            let _: () = msg_send![&*panel, setResolvesAliases: Bool::YES];
            let _: () = msg_send![&*panel, setTitle: &*title];
            let _: () = msg_send![&*panel, setMessage: &*message];
            let _: () = msg_send![&*panel, setDelegate: &*delegate];
            let resp: isize = msg_send![&*panel, runModal];
            let _: () = msg_send![&*panel, setDelegate: nil_delegate];
            resp
        };
        drop(delegate);

        if response != NS_MODAL_RESPONSE_OK {
            return None;
        }
        // SAFETY: `-[NSSavePanel URL]` returns the selected `NSURL` or `nil`.
        let url: Option<Retained<NSURL>> = unsafe { msg_send![&*panel, URL] };
        let path_ns = url?.path()?;
        let path_str = path_ns.to_string();
        if path_str.is_empty() {
            None
        } else {
            Some(PathBuf::from(path_str))
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::path::PathBuf;
    use std::sync::mpsc;

    pub fn install_open_documents_handler(_tx: mpsc::Sender<PathBuf>) {}

    pub fn set_repaint_context(_ctx: egui::Context) {}

    pub fn pick_session_path() -> Option<PathBuf> {
        None
    }
}

/// Registers the OS document-open AppleEvent handler (`'aevt'`/`'odoc'` on macOS; no-op elsewhere).
pub fn install_open_documents_handler(tx: mpsc::Sender<PathBuf>) {
    imp::install_open_documents_handler(tx);
}

/// Registers the `egui::Context` woken when the OS delivers a file-open event.
pub fn set_repaint_context(ctx: egui::Context) {
    imp::set_repaint_context(ctx);
}

/// Opens a unified macOS `NSOpenPanel` allowing `.wav`, `.rf64`, `.wv`, `.tp7` bundles,
/// and stem directories in one modal.
pub fn pick_session_path() -> Option<PathBuf> {
    imp::pick_session_path()
}
