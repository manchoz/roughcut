//! Regression test for macOS `NSOpenPanel` modal runloop re-entrancy inside `eframe`/`winit`.
//!
//! Runs on the OS main thread (`harness = false`) because AppKit `EventLoop` and `NSOpenPanel`
//! require main-thread execution on macOS.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod macos {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send, sel};
    use objc2_foundation::{NSArray, NSDate, NSPoint, NSString};
    use roughcut_core::config::ConfigStore;
    use roughcut_ui::app::RoughCutApp;
    use roughcut_ui::platform::FileOpenHub;
    use roughcut_ui::theme;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }

    const NS_EVENT_TYPE_KEY_DOWN: usize = 10;
    const NS_EVENT_TYPE_APPLICATION_DEFINED: usize = 15;
    const NS_EVENT_MODIFIER_FLAG_COMMAND: usize = 1 << 20;

    fn has_gui_window_server_session() -> bool {
        // SAFETY: CoreGraphics returns a retained CFDictionary when attached to a GUI login
        // session, or NULL in headless/SSH-only environments.
        unsafe {
            let dict = CGSessionCopyCurrentDictionary();
            if dict.is_null() {
                false
            } else {
                CFRelease(dict);
                true
            }
        }
    }

    struct ModalReentrancyHarness {
        inner: RoughCutApp,
        frames: u32,
        triggered: bool,
        done: Arc<AtomicBool>,
    }

    impl eframe::App for ModalReentrancyHarness {
        fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
            if self.done.load(Ordering::SeqCst) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }

            if self.frames == 3 && !self.triggered {
                self.triggered = true;
                let win_num = first_window_number();
                let done = Arc::clone(&self.done);
                let ctx_clone = ctx.clone();

                std::thread::spawn(move || {
                    let watchdog_done = Arc::clone(&done);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(5));
                        if !watchdog_done.load(Ordering::SeqCst) {
                            eprintln!("macos_modal_reentrancy timed out waiting for NSOpenPanel");
                            std::process::exit(2);
                        }
                    });

                    for cycle in 1..=2 {
                        std::thread::sleep(Duration::from_millis(25));
                        // Deliver Cmd+O so RoughCutApp::update invokes open_session_dialog(ctx).
                        post_cmd_o_key_down(win_num);

                        let mut modal_opened = false;
                        for _ in 0..80 {
                            std::thread::sleep(Duration::from_millis(15));
                            if has_modal_window() {
                                modal_opened = true;
                                break;
                            }
                        }
                        if !modal_opened {
                            eprintln!(
                                "expected NSOpenPanel modal window to open after Cmd+O (cycle {cycle})"
                            );
                            std::process::exit(3);
                        }

                        // Exercise the exact macOS AppKit gesture-recognizer failure mode
                        // (`_NSGestureRecognizerSortAndSendDelayedEvents` -> `-[NSRunLoop runUntilDate:]`)
                        // that spins `NSDefaultRunLoopMode` while `NSOpenPanel` is running modal.
                        spin_main_runloop_until_date_from_modal();
                        post_wakeup_event();
                        std::thread::sleep(Duration::from_millis(80));
                        abort_modal();

                        for _ in 0..40 {
                            if !has_modal_window() {
                                break;
                            }
                            post_wakeup_event();
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }

                    done.store(true, Ordering::SeqCst);
                    ctx_clone.request_repaint();
                });
            } else if !self.triggered {
                ctx.request_repaint();
            }

            self.inner.update(ctx, frame);
            self.frames += 1;
        }
    }

    fn system_uptime() -> f64 {
        // SAFETY: `+[NSProcessInfo processInfo]` and `-[NSProcessInfo systemUptime]` are thread-safe.
        unsafe {
            let cls = class!(NSProcessInfo);
            let info: *mut AnyObject = msg_send![cls, processInfo];
            msg_send![info, systemUptime]
        }
    }

    fn first_window_number() -> isize {
        // SAFETY: Invoked on the main thread inside `eframe::App::update`.
        unsafe {
            let app_cls = class!(NSApplication);
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            let windows: *mut AnyObject = msg_send![app, windows];
            let count: usize = msg_send![windows, count];
            if count > 0 {
                let first: *mut AnyObject = msg_send![windows, objectAtIndex: 0usize];
                let nil_sender: Option<&AnyObject> = None;
                let _: () = msg_send![first, makeKeyAndOrderFront: nil_sender];
                return msg_send![first, windowNumber];
            }
            0
        }
    }

    fn has_modal_window() -> bool {
        // SAFETY: `-[NSApplication modalWindow]` returns the active modal panel pointer or nil.
        unsafe {
            let app_cls = class!(NSApplication);
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            let modal: *mut AnyObject = msg_send![app, modalWindow];
            !modal.is_null()
        }
    }

    fn spin_main_runloop_until_date_from_modal() {
        // SAFETY: Schedules `-[NSRunLoop runUntilDate:]` onto the main thread in modal/common modes.
        unsafe {
            let rl_cls = class!(NSRunLoop);
            let main_rl: *mut AnyObject = msg_send![rl_cls, mainRunLoop];
            let soon: Retained<NSDate> =
                msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.02_f64];
            let modal_mode = NSString::from_str("NSModalPanelRunLoopMode");
            let common_mode = NSString::from_str("kCFRunLoopCommonModes");
            let modes = NSArray::from_slice(&[&*modal_mode, &*common_mode]);
            let _: () = msg_send![
                main_rl,
                performSelectorOnMainThread: sel!(runUntilDate:),
                withObject: &*soon,
                waitUntilDone: Bool::NO,
                modes: &*modes
            ];
        }
    }

    fn post_cmd_o_key_down(window_number: isize) {
        // SAFETY: Constructs a standard `NSEvent` key-down and posts it to `NSApplication`'s queue.
        unsafe {
            let s = NSString::from_str("o");
            let loc = NSPoint::new(100.0, 100.0);
            let ev_cls = class!(NSEvent);
            let nil_ctx: Option<&AnyObject> = None;
            let ev: Option<Retained<AnyObject>> = msg_send![
                ev_cls,
                keyEventWithType: NS_EVENT_TYPE_KEY_DOWN,
                location: loc,
                modifierFlags: NS_EVENT_MODIFIER_FLAG_COMMAND,
                timestamp: system_uptime(),
                windowNumber: window_number,
                context: nil_ctx,
                characters: &*s,
                charactersIgnoringModifiers: &*s,
                isARepeat: Bool::NO,
                keyCode: 31u16
            ];
            if let Some(ev) = ev {
                let app_cls = class!(NSApplication);
                let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
                let _: () = msg_send![app, postEvent: &*ev, atStart: Bool::NO];
            }
        }
    }

    fn post_wakeup_event() {
        // SAFETY: Posts a no-op application-defined event to wake `_doModalLoop:peek:`.
        unsafe {
            let ev_cls = class!(NSEvent);
            let loc = NSPoint::new(0.0, 0.0);
            let nil_ctx: Option<&AnyObject> = None;
            let ev: Option<Retained<AnyObject>> = msg_send![
                ev_cls,
                otherEventWithType: NS_EVENT_TYPE_APPLICATION_DEFINED,
                location: loc,
                modifierFlags: 0usize,
                timestamp: system_uptime(),
                windowNumber: 0isize,
                context: nil_ctx,
                subtype: 0i16,
                data1: 0isize,
                data2: 0isize
            ];
            if let Some(ev) = ev {
                let app_cls = class!(NSApplication);
                let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
                let _: () = msg_send![app, postEvent: &*ev, atStart: Bool::NO];
            }
        }
    }

    fn abort_modal() {
        // SAFETY: `-[NSApplication abortModal]` is documented by AppKit as safe to call from
        // background threads to terminate an active `runModal` loop.
        unsafe {
            let app_cls = class!(NSApplication);
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            let _: () = msg_send![app, abortModal];
        }
    }

    pub fn run() {
        if !has_gui_window_server_session() {
            eprintln!("skipping macos_modal_reentrancy: no WindowServer GUI session");
            return;
        }

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let cfg_dir = std::env::temp_dir().join(format!(
            "roughcut_macos_modal_test_{}_{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&cfg_dir).expect("create temp config dir");
        let store = ConfigStore::resolve(Some(&cfg_dir)).expect("resolve temp config store");
        let file_open_hub = FileOpenHub::new_with_cli_arg(None);

        let native_options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size([1020.0, 640.0]),
            ..Default::default()
        };

        let done = Arc::new(AtomicBool::new(false));
        let done_check = Arc::clone(&done);
        let run_res = eframe::run_native(
            "Rough/Cut Modal Reentrancy Test",
            native_options,
            Box::new(move |cc| {
                theme::apply_industrial_theme(&cc.egui_ctx);
                file_open_hub.set_repaint_context(cc.egui_ctx.clone());
                Ok(Box::new(ModalReentrancyHarness {
                    inner: RoughCutApp::new_headless(store, file_open_hub),
                    frames: 0,
                    triggered: false,
                    done,
                }))
            }),
        );
        let _ = std::fs::remove_dir_all(&cfg_dir);
        run_res.expect("eframe::run_native should succeed");
        assert!(
            done_check.load(Ordering::SeqCst),
            "modal re-entrancy test exited before completing modal check"
        );
    }
}

#[cfg(target_os = "macos")]
fn main() {
    macos::run();
}
