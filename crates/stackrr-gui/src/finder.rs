//! Files opened from Finder. macOS hands them to a running app as an "open documents" Apple Event.
//! Usually i would have expected command line arguments...

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use eframe::egui;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AnyThread, define_class, msg_send, sel};
use objc2_app_kit::NSApplicationWillFinishLaunchingNotification;
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSNotification, NSNotificationCenter};

const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

static PENDING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();

define_class!(
    // SAFETY: NSObject has no subclassing requirements and Listener has no Drop.
    #[unsafe(super(NSObject))]
    #[name = "StackrrFinderListener"]
    struct Listener;

    impl Listener {
        #[unsafe(method(willFinishLaunching:))]
        fn will_finish_launching(&self, _note: &NSNotification) {
            // AppKit installs its own handler before this, so ours has to come now.
            let manager = NSAppleEventManager::sharedAppleEventManager();
            let handler: &AnyObject = self;
            let _: () = unsafe {
                msg_send![&manager, setEventHandler: handler, andSelector: sel!(openDocuments:withReply:), forEventClass: CORE_EVENT_CLASS, andEventID: OPEN_DOCUMENTS]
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
pub fn take(ctx: &egui::Context) -> Vec<PathBuf> {
    CONTEXT.get_or_init(|| ctx.clone());
    std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()))
}
