//! Commands of the menu bar: the native menu bar on macOS, a menu row in the top bar elsewhere.

use crate::icons::{self, Icon};
use eframe::egui::{Context, Key, KeyboardShortcut, ModifierNames, Modifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Command {
    OpenFolder,
    OpenImages,
    OpenProject,
    SaveProject,
    Render,
    CancelRender,
    Save,
    SaveDepth,
    SaveTransforms,
    Undo,
    Redo,
    Settings,
    CheckAll,
    CheckEverySecond,
    CheckEveryThird,
    UncheckAll,
    SortByName,
    SortByCaptureTime,
    ReverseOrder,
    PreviousSource,
    NextSource,
    Stack,
    Retouch,
    Export,
    View3d,
    SideBySide,
    Stacked,
    ResultOnly,
    DepthMap,
    SourceMap,
    LivePreview,
    ZoomIn,
    ZoomOut,
    Fit,
    ActualPixels,
    Shortcuts,
    CheckForUpdates,
    About,
    /// so quitting can ask first while files are being saved
    Quit,
}

pub enum Entry {
    Item(Command),
    Separator,
}

use Command::*;
use Entry::{Item, Separator};

pub const MENUS: &[(&str, &[Entry])] = &[
    (
        "File",
        &[
            Item(OpenFolder),
            Item(OpenImages),
            Item(OpenProject),
            Separator,
            Item(Render),
            Item(CancelRender),
            Separator,
            Item(Save),
            Item(SaveDepth),
            Item(SaveTransforms),
            Separator,
            Item(SaveProject),
            Separator,
            Item(Quit),
        ],
    ),
    ("Edit", &[Item(Undo), Item(Redo), Separator, Item(Settings)]),
    (
        "Selection",
        &[
            Item(CheckAll),
            Item(CheckEverySecond),
            Item(CheckEveryThird),
            Item(UncheckAll),
            Separator,
            Item(SortByName),
            Item(SortByCaptureTime),
            Item(ReverseOrder),
            Separator,
            Item(PreviousSource),
            Item(NextSource),
        ],
    ),
    (
        "View",
        &[
            Item(Stack),
            Item(Retouch),
            Item(Export),
            Item(View3d),
            Separator,
            Item(SideBySide),
            Item(Stacked),
            Item(ResultOnly),
            Separator,
            Item(DepthMap),
            Item(SourceMap),
            Item(LivePreview),
            Separator,
            Item(ZoomIn),
            Item(ZoomOut),
            Item(Fit),
            Item(ActualPixels),
        ],
    ),
    ("Help", &[Item(Shortcuts), Separator, Item(CheckForUpdates), Item(About)]),
];

impl Command {
    pub fn label(self) -> &'static str {
        match self {
            OpenFolder => "Open Folder\u{2026}",
            OpenImages => "Open Images\u{2026}",
            OpenProject => "Open Project\u{2026}",
            SaveProject => "Save Project\u{2026}",
            Render => "Render",
            CancelRender => "Cancel Render",
            Save => "Save Output\u{2026}",
            SaveDepth => "Save Depth Map\u{2026}",
            SaveTransforms => "Save Transforms\u{2026}",
            Undo => "Undo Stroke",
            Redo => "Redo Stroke",
            Settings => "Settings\u{2026}",
            CheckAll => "Check All",
            CheckEverySecond => "Check Every Second",
            CheckEveryThird => "Check Every Third",
            UncheckAll => "Uncheck All",
            SortByName => "Sort by Name",
            SortByCaptureTime => "Sort by Capture Time",
            ReverseOrder => "Reverse Order",
            PreviousSource => "Previous Source",
            NextSource => "Next Source",
            Stack => "Stack",
            Retouch => "Retouch",
            Export => "Export",
            View3d => "3D",
            SideBySide => "Source Beside Result",
            Stacked => "Source Above Result",
            ResultOnly => "Result Only",
            DepthMap => "Depth Map",
            SourceMap => "Source Map",
            LivePreview => "Live Preview",
            ZoomIn => "Zoom In",
            ZoomOut => "Zoom Out",
            Fit => "Fit to Window",
            ActualPixels => "Actual Pixels",
            Shortcuts => "Keyboard Shortcuts",
            CheckForUpdates => "Check for Updates\u{2026}",
            About => "About stackrr",
            Quit => "Quit stackrr",
        }
    }

    /// Shown with a check mark.
    pub fn is_toggle(self) -> bool {
        matches!(
            self,
            SortByName
                | SortByCaptureTime
                | ReverseOrder
                | Stack
                | Retouch
                | Export
                | View3d
                | SideBySide
                | Stacked
                | ResultOnly
                | DepthMap
                | SourceMap
                | LivePreview
        )
    }

    pub fn shortcut(self) -> Option<KeyboardShortcut> {
        let cmd = |key| Some(KeyboardShortcut::new(Modifiers::COMMAND, key));
        let shift_cmd = |key| Some(KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, key));
        match self {
            OpenFolder => cmd(Key::O),
            OpenImages => shift_cmd(Key::O),
            OpenProject => Some(KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::ALT, Key::O)),
            SaveProject => Some(KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::ALT, Key::S)),
            Render => cmd(Key::R),
            CancelRender => cmd(Key::Period),
            Save => cmd(Key::S),
            Undo => cmd(Key::Z),
            Redo => shift_cmd(Key::Z),
            Settings => cmd(Key::Comma),
            CheckAll => cmd(Key::A),
            UncheckAll => shift_cmd(Key::A),
            Stack => cmd(Key::Num1),
            Retouch => cmd(Key::Num2),
            Export => cmd(Key::Num3),
            View3d => cmd(Key::Num4),
            ZoomIn => cmd(Key::Plus),
            ZoomOut => cmd(Key::Minus),
            Fit => cmd(Key::Num0),
            ActualPixels => Some(KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::ALT, Key::Num0)),
            Shortcuts => cmd(Key::Slash),
            Quit => cmd(Key::Q),
            _ => None,
        }
    }

    /// The shortcut as menus show: symbols on macOS, Ctrl+Shift+O elsewhere. There the plus and
    /// minus keys go by name, Ctrl++ is hard to read.
    pub fn shortcut_text(self, ctx: &Context) -> Option<String> {
        let sc = self.shortcut()?;
        let mac = ctx.os().is_mac();
        let is_short = !matches!(sc.logical_key, Key::Plus | Key::Minus);
        let names = if mac { ModifierNames::SYMBOLS } else { ModifierNames { is_short, ..ModifierNames::NAMES } };
        Some(sc.format(&names, mac))
    }

    /// The keys of the shortcut or hint one by one, modifiers on macOS as icons.
    pub fn keys(self, ctx: &Context) -> Vec<String> {
        let Some(sc) = self.shortcut() else { return self.hint().into_iter().collect() };
        let mac = ctx.os().is_mac();
        let [shift, alt, cmd] = [Icon::ArrowBigUp, Icon::Option, Icon::Command].map(icons::glyph);
        let names = if mac {
            ModifierNames { shift: &shift, mac_alt: &alt, mac_cmd: &cmd, concat: " ", ..ModifierNames::SYMBOLS }
        } else {
            ModifierNames { is_short: true, concat: " ", ..ModifierNames::NAMES }
        };
        sc.format(&names, mac).split(' ').map(String::from).collect()
    }

    /// A second shortcut handled by the app only: Cmd+= zooms in like Cmd+Plus without Shift on US
    /// keyboards, where + is Shift and =. Ctrl+Y redoes on Windows and Linux.
    pub fn alternate_shortcut(self) -> Option<KeyboardShortcut> {
        match self {
            ZoomIn => Some(KeyboardShortcut::new(Modifiers::COMMAND, Key::Equals)),
            #[cfg(not(target_os = "macos"))]
            Redo => Some(KeyboardShortcut::new(Modifiers::COMMAND, Key::Y)),
            _ => None,
        }
    }

    /// Single keys handled by the canvas.
    pub fn hint(self) -> Option<String> {
        match self {
            PreviousSource => Some(icons::glyph(Icon::ArrowUp)),
            NextSource => Some(icons::glyph(Icon::ArrowDown)),
            DepthMap => Some("D".into()),
            _ => None,
        }
    }
}
