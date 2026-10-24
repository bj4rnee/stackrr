//! Commands of the menu bar: the native menu bar on macOS, a menu row in the top bar elsewhere.

use eframe::egui::{Key, KeyboardShortcut, Modifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Command {
    OpenFolder,
    OpenImages,
    OpenProject,
    SaveProject,
    Render,
    Save,
    SaveDepth,
    SaveTransforms,
    Undo,
    Redo,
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
            Separator,
            Item(Save),
            Item(SaveDepth),
            Item(SaveTransforms),
            Separator,
            Item(SaveProject),
        ],
    ),
    ("Edit", &[Item(Undo), Item(Redo)]),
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
    ("Help", &[Item(Shortcuts), Separator, Item(About)]),
];

impl Command {
    pub fn label(self) -> &'static str {
        match self {
            OpenFolder => "Open Folder…",
            OpenImages => "Open Images…",
            OpenProject => "Open Project…",
            SaveProject => "Save Project…",
            Render => "Render",
            Save => "Save Output…",
            SaveDepth => "Save Depth Map…",
            SaveTransforms => "Save Transforms…",
            Undo => "Undo Stroke",
            Redo => "Redo Stroke",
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
            SaveProject => shift_cmd(Key::S),
            Render => cmd(Key::R),
            Save => cmd(Key::S),
            Undo => cmd(Key::Z),
            Redo => shift_cmd(Key::Z),
            Stack => cmd(Key::Num1),
            Retouch => cmd(Key::Num2),
            Export => cmd(Key::Num3),
            View3d => cmd(Key::Num4),
            ZoomIn => cmd(Key::Equals),
            ZoomOut => cmd(Key::Minus),
            Fit => cmd(Key::Num0),
            ActualPixels => Some(KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::ALT, Key::Num0)),
            Quit => cmd(Key::Q),
            _ => None,
        }
    }

    /// Single keys handled by the canvas, shown next to the menu entry only.
    pub fn hint(self) -> Option<&'static str> {
        match self {
            PreviousSource => Some("↑"),
            NextSource => Some("↓"),
            DepthMap => Some("D"),
            _ => None,
        }
    }
}
