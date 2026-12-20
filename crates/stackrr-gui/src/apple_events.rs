//! Apple Events: files opened from Finder (macOS hands to a running app as "open documents"
//! instead of command line arguments) and the "quit" event that the Dock Quit, logout, restart
//! and shutdown send.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use eframe::egui;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AnyThread, MainThreadMarker, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSApplicationWillFinishLaunchingNotification};
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSNotification, NSNotificationCenter};

const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
const QUIT_APPLICATION: u32 = u32::from_be_bytes(*b"quit");
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
const ERROR_NUMBER: u32 = u32::from_be_bytes(*b"errn");
/// `userCanceledErr`: the reply that cancels a logout, restart or shutdown.
const USER_CANCELED: i32 = -128;

static PENDING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();
/// Whether quitting now would lose work. Set by the app every frame.
static UNSAVED: AtomicBool = AtomicBool::new(false);
/// A quit event arrived while work was unsaved.
static QUIT: AtomicBool = AtomicBool::new(false);

define_class!(
    // SAFETY: NSObject has no subclassing requirements and Listener has no Drop.
    #[unsafe(super(NSObject))]
    #[name = "StackrrAppleEventListener"]
    struct Listener;

    impl Listener {
        #[unsafe(method(willFinishLaunching:))]
        fn will_finish_launching(&self, _note: &NSNotification) {
            // AppKit installs its own handlers before this, so ours have to come now.
            let manager = NSAppleEventManager::sharedAppleEventManager();
            let handler: &AnyObject = self;
            let _: () = unsafe {
                msg_send![&manager, setEventHandler: handler, andSelector: sel!(openDocuments:withReply:), forEventClass: CORE_EVENT_CLASS, andEventID: OPEN_DOCUMENTS]
            };
            let _: () = unsafe {
                msg_send![&manager, setEventHandler: handler, andSelector: sel!(quit:withReply:), forEventClass: CORE_EVENT_CLASS, andEventID: QUIT_APPLICATION]
            };
        }

        #[unsafe(method(openDocuments:withReply:))]
        fn open_documents(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            let list: Option<Retained<NSAppleEventDescriptor>> = unsafe { msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT] };
            let Some(list) = list else { return };
            let paths = (1..=list.numberOfItems())
                .filter_map(|i| list.descriptorAtIndex(i))
                .filter_map(|d| d.fileURLValue())
                .filter_map(|url| url.to_file_path());
            PENDING.lock().unwrap_or_else(|e| e.into_inner()).extend(paths);
            if let Some(ctx) = CONTEXT.get() {
                ctx.request_repaint();
            }
        }

        /// Quit as AppKit would when nothing is unsaved. Otherwise the app asks first, and the
        /// reply cancels a logout so it doesn't wait for the answer.
        #[unsafe(method(quit:withReply:))]
        fn quit(&self, _event: &NSAppleEventDescriptor, reply: &NSAppleEventDescriptor) {
            let Some(mtm) = MainThreadMarker::new() else { return };
            let app = NSApplication::sharedApplication(mtm);
            if !UNSAVED.load(Ordering::Relaxed) {
                app.terminate(None);
                return;
            }
            // eframe runs no frame for a minimized or hidden window, so the question needs it back.
            app.unhide(None);
            for window in app.windows().to_vec() {
                if window.isMiniaturized() {
                    window.deminiaturize(None);
                }
            }
            let canceled = NSAppleEventDescriptor::descriptorWithInt32(USER_CANCELED);
            let _: () = unsafe { msg_send![reply, setParamDescriptor: &*canceled, forKeyword: ERROR_NUMBER] };
            QUIT.store(true, Ordering::Relaxed);
            if let Some(ctx) = CONTEXT.get() {
                ctx.request_repaint();
            }
        }
    }
);

/// Start listening. Call before the event loop runs, so files that launch the app arrive too.
pub fn listen() {
    let listener: Retained<Listener> = unsafe { msg_send![Listener::alloc(), init] };
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &listener,
            sel!(willFinishLaunching:),
            Some(NSApplicationWillFinishLaunchingNotification),
            None,
        );
    }
    // The notification center and the event manager keep no strong reference.
    std::mem::forget(listener);
}

/// The files opened since the last call. `ctx` gets a repaint for later ones.
pub fn take_opened(ctx: &egui::Context) -> Vec<PathBuf> {
    CONTEXT.get_or_init(|| ctx.clone());
    std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Whether a quit event asked to quit while work was unsaved, since the last call.
pub fn take_quit() -> bool {
    QUIT.swap(false, Ordering::Relaxed)
}

/// Tell the quit handler whether quitting now would lose work.
pub fn set_unsaved(unsaved: bool) {
    UNSAVED.store(unsaved, Ordering::Relaxed);
}
