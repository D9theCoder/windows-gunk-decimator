//! The tutorial: a tour of the real window. Everything except the explained part is dim, and a card
//! next to it says what the part does. A click on another part explains that part. Clicks never
//! reach the controls below, so nobody can start something by accident.

use std::cell::Cell;
use std::fmt::Write;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{MapWindowPoints, ScreenToClient, HDC};
use windows_sys::Win32::UI::Controls::{NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DrawMenuBar, GetClientRect, GetDlgItem, GetMenu, GetMenuItemRect,
    GetScrollInfo, GetWindowLongPtrW, GetWindowRect, IsWindowVisible, SendMessageW,
    SetWindowLongPtrW, CREATESTRUCTW, DM_GETDEFID, ES_MULTILINE, ES_READONLY, GWLP_USERDATA,
    IDCANCEL, SB_VERT, SCROLLINFO, SIF_RANGE, SM_CXVSCROLL, WM_CLOSE, WM_COMMAND, WM_CREATE,
    WM_ERASEBKGND, WM_NCDESTROY, WM_NOTIFY, WM_SIZE, WM_THEMECHANGED, WM_USER, WS_CHILD,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use super::custom_draw::{self, look, ButtonKind, HeaderStyle};
use super::gfx::{Align, Rect, Scale};
use super::modal::{self, title_font, CardPlace, WM_CARD_PLACE, WM_OUTSIDE_CLICK};
use super::theme::Palette;
use super::win::{create_control, load_system_dll, place, scale, set_text};
use super::{
    create_name, scroll, View, WindowState, IDC_ACTIVITY, IDC_BTN_ADMIN, IDC_BTN_CANCEL,
    IDC_BTN_CHANGES, IDC_BTN_CLEAN, IDC_BTN_LOG, IDC_BTN_MAP_UP, IDC_BTN_RADAR, IDC_BTN_SCAN,
    IDC_BTN_SELECT, IDC_CHK_DRY_RUN, IDC_CMB_FILTER, IDC_CMB_RADAR, IDC_EDT_FILTER, IDC_LISTVIEW,
    IDC_LOG, IDC_MAP, IDC_SCAN_LABEL, IDC_SUMMARY, IDC_TREE, IDC_TREE_HEADER, IDC_VIEW_CLEAN,
    IDC_VIEW_MAP,
};

// The bindings have no `Richedit.h`.
const EM_SETBKGNDCOLOR: u32 = WM_USER + 67;
const EM_SETTEXTEX: u32 = WM_USER + 97;
const EM_SETZOOM: u32 = WM_USER + 225;

/// Keeps the space of the scroll bar, so that the lines always have the same width.
const ES_DISABLENOSCROLL: u32 = 0x2000;

/// `SETTEXTEX`. Zero means: replace the text, and read it with the code page of the system.
#[repr(C)]
#[derive(Default)]
struct SetText {
    flags: u32,
    code_page: u32,
}

const TOUR_CLASS: &str = "WgdTourCard";
const IDD_TEXT: usize = 100;
const IDD_BACK: usize = 101;
pub const IDD_NEXT: usize = 102;
const IDD_END: usize = IDCANCEL as usize;

const CARD_WIDTH: i32 = 440;
const CARD_MAX_HEIGHT: i32 = 640;
const MARGIN: i32 = 20;
const TITLE_HEIGHT: i32 = 28;
const BUTTON_HEIGHT: i32 = 32;

enum Part {
    Text(&'static str),
    Heading(&'static str),
    /// Numbered from 1 after each heading.
    Step(&'static str),
    /// Name of a control or menu item, and what it does.
    Item(&'static str, &'static str),
    /// Something that protects the user's files.
    Safe(&'static str),
    /// Something to know before a click.
    Careful(&'static str),
}

use Part::{Careful, Heading, Item, Safe, Step, Text};

enum Target {
    /// The card is in the center, and nothing is marked.
    Window,
    /// Control ids. Hidden controls do not count.
    Controls(&'static [usize]),
    /// Position in the menu bar.
    Menu(i32),
}

use Target::{Controls, Menu, Window};

/// One stop of the tour.
struct Stop {
    title: &'static str,
    target: Target,
    view: View,
    parts: &'static [Part],
}

const STOPS: [Stop; 22] = [
    Stop {
        title: "Welcome to wgd",
        target: Window,
        view: View::Clean,
        parts: &[
            Text("Windows and your apps leave files behind that you no longer need. Over time they fill your disk. wgd finds these files, shows how much space they use, and deletes only what you choose."),
            Text("This tour shows you each button and menu. Click Next to continue, or click any part of the window to learn about it."),
            Safe("During the tour, your clicks only explain things. Nothing starts, and nothing is deleted."),
        ],
    },
    Stop {
        title: "Step 1: Scan",
        target: Controls(&[IDC_BTN_SCAN, IDC_BTN_CANCEL]),
        view: View::Clean,
        parts: &[
            Text("Start here. wgd looks for files that can go. It only looks, and it changes nothing. This usually takes less than a minute."),
            Text("The next time you open wgd, it shows the last result at once and scans again by itself."),
            Text("While wgd works, this button changes to Stop. You can click Stop at any time."),
        ],
    },
    Stop {
        title: "Step 2: Look at the list",
        target: Controls(&[IDC_LISTVIEW]),
        view: View::Clean,
        parts: &[
            Text("The list is empty until the first scan. After the scan, you see a few groups, for example Browsers or Games. Click a group to see the items inside it."),
            Item("Check mark", "Only items with a check mark are cleaned. The safe items already have one. Click the box to change it."),
            Item("Safe, green", "Windows or the app makes these files again when it needs them."),
            Item("Review, yellow", "Read what it is first. You decide if the files can go."),
            Item("Box of a group", "Selects all safe items in the group. You select each item to review yourself."),
            Item("Size", "How much space it uses. A longer bar means more space."),
            Item("A second size", "Some items keep new files, because an app can still need them. Then you see both sizes, for example: 80 MB can be cleaned, 2.6 GB is newer than 24 hours. You can change the time with My Rules in the Tools menu."),
            Item("AI coding agents", "You see this group only if you use a tool such as Claude Code or Codex. It holds temporary files and logs. Your chats and settings stay."),
            Item("What it is", "One sentence about the item. It also tells you if an app is still open."),
            Text("Right-click an item to open its folder or to hide it in the future. Never Scan This Rule turns off everything that the same rule finds. You can turn it on again with My Rules in the Tools menu."),
        ],
    },
    Stop {
        title: "Step 3: Preview or clean",
        target: Controls(&[IDC_BTN_CLEAN]),
        view: View::Clean,
        parts: &[
            Text("This button works on all items with a check mark. Its name tells you what it does now."),
            Item("Preview cleanup", "You see this name when Preview only is on. wgd shows how much space you would get. It deletes nothing."),
            Item("Clean selected", "You see this name when Preview only is off. wgd asks you one more time, and then it starts."),
            Safe("Items to review go to the Recycle Bin. You can get them back with Undo Last Cleanup in the Tools menu."),
            Careful("Safe items are deleted directly, because Windows or the apps make them again. If you are not sure about an item, remove its check mark."),
        ],
    },
    Stop {
        title: "The Preview only switch",
        target: Controls(&[IDC_CHK_DRY_RUN]),
        view: View::Clean,
        parts: &[
            Text("With the switch on, wgd only shows what it would do."),
            Text("Turn it off when you really want to delete the files."),
            Safe("Preview only is on each time you open wgd."),
        ],
    },
    Stop {
        title: "What to scan",
        target: Controls(&[IDC_SCAN_LABEL]),
        view: View::Clean,
        parts: &[
            Text("Each box is a drive, a Linux system of WSL, or Docker. A scan looks only at the boxes with a check mark."),
            Text("On a drive without Windows, the scan also finds the build folders of your projects."),
            Careful("Linux and Docker have no Recycle Bin here. What you clean there is gone."),
        ],
    },
    Stop {
        title: "Your drives",
        target: Controls(&[IDC_SUMMARY]),
        view: View::Clean,
        parts: &[
            Text("Each long bar is one of your drives. After a scan, the colored end shows the part that wgd can clean."),
            Text("The second bar shows this part larger, with one block for each group. Click a block to see only this group in the list. Click it again to see everything."),
        ],
    },
    Stop {
        title: "Find an item",
        target: Controls(&[IDC_EDT_FILTER, IDC_CMB_FILTER]),
        view: View::Clean,
        parts: &[
            Item("Search box", "Type a word, for example chrome, to see only the items with this word."),
            Item("List next to it", "Shows only one kind of item, for example only the safe ones."),
            Text("Items that you do not see keep their check marks. wgd tells you before a cleanup if they are included."),
        ],
    },
    Stop {
        title: "The Select button",
        target: Controls(&[IDC_BTN_SELECT]),
        view: View::Clean,
        parts: &[
            Text("Changes many check marks with one click. You can select all safe items, remove all check marks, go back to the default, or hide the current item in all later scans."),
        ],
    },
    Stop {
        title: "The folder panel",
        target: Controls(&[IDC_TREE, IDC_TREE_HEADER]),
        view: View::Clean,
        parts: &[
            Text("Do you want to know what is inside an item? Click Folder Panel in the View menu. A new part opens on the right of the list."),
            Text("Then click an item in the list, and the panel shows the folders inside it with their sizes. It is only for information."),
        ],
    },
    Stop {
        title: "Messages and the log",
        target: Controls(&[IDC_BTN_LOG, IDC_ACTIVITY, IDC_LOG]),
        view: View::Clean,
        parts: &[
            Text("This line shows what wgd is doing now."),
            Text("Click Log to open a diary with everything that wgd did. You do not need it for normal use, but it helps if you have a question."),
        ],
    },
    Stop {
        title: "Restart as Admin",
        target: Controls(&[IDC_BTN_ADMIN]),
        view: View::Clean,
        parts: &[
            Text("A few files belong to Windows, and only an administrator can delete them. The list tells you which items need this."),
            Text("Click this button to open wgd again with these rights. Windows asks you to allow it. For a normal cleanup you do not need it."),
            Text("On the Disk map page, the same button measures faster."),
        ],
    },
    Stop {
        title: "Two pages",
        target: Controls(&[IDC_VIEW_CLEAN, IDC_VIEW_MAP]),
        view: View::Map,
        parts: &[
            Item("Clean up", "The page with the list. Use it to get space back."),
            Item("Disk map", "A picture of your disk. Use it when your disk is full and you do not know why."),
            Text("The tour now shows you the Disk map."),
        ],
    },
    Stop {
        title: "Choose what to measure",
        target: Controls(&[IDC_CMB_RADAR, IDC_BTN_RADAR, IDC_BTN_CHANGES, IDC_BTN_MAP_UP]),
        view: View::Map,
        parts: &[
            Step("Choose a drive or a folder. To check your full PC, choose C:\\."),
            Step("Click Measure. The first time, a full drive can take a few minutes. The next time takes only seconds, because wgd reads only what changed."),
            Step("Later, click Up to go back to the larger folder."),
            Step("Measure again after some days and click Changes. It shows what grew since then."),
        ],
    },
    Stop {
        title: "The Disk map",
        target: Controls(&[IDC_MAP]),
        view: View::Map,
        parts: &[
            Text("After you click Measure, each box here is a folder or a file. A larger box uses more space."),
            Text("Point at a box to see its name and size. Click it to look inside. Right-click it to open the folder in Windows."),
            Item("Green and yellow boxes", "wgd can clean them. Scan first to see these colors."),
            Item("Striped boxes with a lock", "Protected. wgd never deletes them."),
            Item("Boxes in other colors", "Normal folders. The colors only help you to see where a folder ends."),
            Safe("This page only looks. You cannot delete anything here by accident."),
        ],
    },
    Stop {
        title: "File menu",
        target: Menu(0),
        view: View::Clean,
        parts: &[
            Item("Scan", "The same as the Scan button."),
            Item("Clean Selected", "The same as the button at the top right. With Preview only on, it is only a preview."),
            Item("Measure Disk Map", "The same as Measure on the Disk map page."),
            Item("Stop Current Operation", "Stops what wgd is doing now. The Esc key does the same."),
            Item("Import Rules", "For advanced users. Adds a file with more cleaning rules. wgd checks it first and refuses rules that touch protected folders."),
            Item("Add My Own Folder", "You choose a folder that is not in the list. Each later scan then lists it, and you can clean it."),
            Careful("A cleanup removes everything in this folder. Never choose a folder with your photos or documents."),
            Item("Restart as Admin", "The same as the button at the bottom right."),
            Item("Exit", "Closes wgd."),
        ],
    },
    Stop {
        title: "Select menu",
        target: Menu(1),
        view: View::Clean,
        parts: &[
            Text("These items change many check marks at once. They delete nothing."),
            Item("All Safe Items", "Selects all safe items and removes all other check marks. This is the best choice for most people."),
            Item("Nothing", "Removes all check marks."),
            Item("Reset to Default", "wgd remembers what you select and clear, also for the next start. This forgets it: the safe items are selected, and the items to review are not."),
            Item("Parts of the Current Item", "Click an item first. Then you can choose the single files and folders inside it, for example two of your downloads. All others stay."),
            Item("Hide the Current Item", "Hides the item that you clicked, now and in all later scans. You can show it again with Hidden Items in the Tools menu."),
        ],
    },
    Stop {
        title: "Tools menu",
        target: Menu(2),
        view: View::Clean,
        parts: &[
            Item("What Grew", "Compares the last two measurements of the Disk map, or older ones. It shows which folders grew. You need two measurements from different days."),
            Item("Large and Old Files", "Lists files larger than 100 MB and how old they are. You select what you no longer need, and it goes to the Recycle Bin."),
            Item("Duplicate Files", "Finds files with exactly the same content. One copy always stays."),
            Item("Windows Space", "Shows what Windows itself uses, for example an old version of Windows. wgd does not delete it, but it opens the right tool of Windows for you."),
            Item("My Rules", "Shows everything that wgd looks for. Turn a rule off to leave its files alone, change how long new files stay, or make a rule for a folder of your own."),
            Item("Undo Last Cleanup", "Puts the items to review from the last cleanup back to their old places. It works until you empty the Recycle Bin."),
            Item("Hidden Items", "Shows everything that you told wgd to hide. Remove a line, and the next scan shows it again."),
            Item("Project Folders", "For people who write software. Choose where your projects are, and wgd finds large build folders in them. It never touches your own code."),
            Item("Cleanup History", "Shows each earlier cleanup, and how much space you got back. Click an arrow to see its items."),
            Heading("Only for Linux on Windows (WSL)"),
            Text("If you do not know what WSL is, you do not need the next two items."),
            Item("Shrink WSL Disk", "Linux keeps its files in one large file that never gets smaller by itself. This tool makes it smaller and keeps your Linux files."),
            Careful("This stops all Linux windows and Docker. Save your work in them first."),
            Item("Clean WSL Caches", "Deletes temporary files inside Linux. wgd asks you first."),
        ],
    },
    Stop {
        title: "View menu",
        target: Menu(3),
        view: View::Clean,
        parts: &[
            Text("This menu changes only what you see."),
            Item("Clean Up", "Shows the page with the list."),
            Item("Disk Map", "Shows the picture of your disk."),
            Item("Folder Panel", "Shows or hides a part on the right of the list. It shows the folders inside the current item."),
            Item("Log", "Shows or hides the diary at the bottom."),
            Item("Show Empty Items", "Also lists places where the scan found nothing to clean."),
            Item("Theme of Windows", "Uses light or dark colors, the same as Windows."),
            Item("Light Theme", "Always uses light colors."),
            Item("Dark Theme", "Always uses dark colors."),
            Item("Refresh Drives", "Reads the free space again, for example after you connect a USB disk."),
        ],
    },
    Stop {
        title: "Help menu",
        target: Menu(4),
        view: View::Clean,
        parts: &[
            Item("Tutorial", "Starts this tour again. The F1 key does the same."),
            Item("Check for Updates", "Looks for a newer wgd now. wgd asks you before it installs anything."),
            Item("Check Automatically Each Day", "With a check mark, wgd looks for a newer version at most once a day. A small button at the bottom tells you if there is one."),
            Item("Check the Built-in Rules", "For advanced users. Checks that the built-in rules do not touch protected folders."),
            Item("About wgd", "Shows the version, and the folder where wgd keeps its settings."),
        ],
    },
    Stop {
        title: "What to expect",
        target: Window,
        view: View::Clean,
        parts: &[
            Heading("During a cleanup"),
            Text("A cleanup takes from a few seconds to some minutes. Close your browser and other apps first, because wgd skips files that are in use."),
            Heading("After a cleanup"),
            Item("Some files are in the Recycle Bin", "These are the items to review. Use your PC for some days. If nothing is missing, empty the Recycle Bin to get this space too. The button Empty Recycle Bin after a cleanup does it at once. It deletes everything in the bin, also the files that you put there, and you cannot get them back."),
            Item("You have more free space", "The top of the window shows how much. It can be a little less than in the preview, because some files were in use."),
            Item("Some apps start slowly once", "They make their helper files again. The next start is normal."),
            Item("Games can stutter at first", "Only if you cleaned a graphics cache. It goes away after a short time."),
            Item("You are still signed in", "Normal cleanups do not touch your logins. Only the yellow items with the name Reset App Data sign you out, and wgd tells you before."),
            Heading("How often?"),
            Text("Once a month is enough for most people. The files come back with time, and that is normal."),
        ],
    },
    Stop {
        title: "Questions and answers",
        target: Window,
        view: View::Clean,
        parts: &[
            Item("Can wgd break Windows?", "The important parts of Windows are protected, and you cannot turn this off. Green items are safe. For yellow items, read what they are first."),
            Item("I cleaned something that I need", "Open the Tools menu and click Undo Last Cleanup. This works for the yellow items."),
            Item("Some files were in use. What now?", "Close the app and clean again, or leave it. Nothing is wrong."),
            Item("I cannot select an item", "The item is only for information. Double-click it to open its folder."),
            Item("Does wgd send my data anywhere?", "No. wgd only asks GitHub if there is a new version. You can turn this off in the Help menu."),
            Item("How do I remove wgd?", "Close it, and then delete wgd.exe and the files next to it that start with wgd-. wgd does not run in the background."),
            Heading("Keys that save time"),
            Text("F1 tutorial, F5 scan, Esc stop, Ctrl+F search box, Ctrl+1 and Ctrl+2 change the page, Ctrl+L log."),
            Safe("You are ready. Click Finish, and then click Scan."),
        ],
    },
];

fn push_escaped(out: &mut String, text: &str) {
    for unit in text.encode_utf16() {
        match u8::try_from(unit).map(char::from) {
            Ok(c @ ('\\' | '{' | '}')) => {
                out.push('\\');
                out.push(c);
            }
            Ok(c) if c.is_ascii() => out.push(c),
            _ => {
                let _ = write!(out, "\\u{}?", unit as i16);
            }
        }
    }
}

/// The text of a step as rich text. Sizes are in half points and distances in twentieths of a point.
fn rich_text(step: &Stop, font: &str, palette: &Palette) -> String {
    let mut out = format!("{{\\rtf1\\ansi\\deff0{{\\fonttbl{{\\f0 {font};}}}}{{\\colortbl;");
    for color in [palette.text, palette.muted, palette.safe, palette.review] {
        let [r, g, b] = [0, 8, 16].map(|shift| (color >> shift) & 0xFF);
        let _ = write!(out, "\\red{r}\\green{g}\\blue{b};");
    }
    out.push_str("}\\f0\\fs20\\cf1 ");
    let mut paragraph = |format: &str, bold: &str, text: &str| {
        let _ = write!(out, "\\pard\\sl276\\slmult1{format} ");
        if !bold.is_empty() {
            out.push_str("{\\b ");
            push_escaped(&mut out, bold);
            out.push('}');
        }
        push_escaped(&mut out, text);
        out.push_str("\\par\n");
    };
    let mut number = 0;
    for part in step.parts {
        match part {
            Text(text) => paragraph("\\sa140\\fs20\\cf1", "", text),
            Heading(text) => {
                number = 0;
                paragraph("\\sb160\\sa80\\fs24\\cf1", text, "");
            }
            Step(text) => {
                number += 1;
                let format = "\\fi-360\\li360\\tx360\\sa90\\fs20\\cf1";
                paragraph(format, &format!("{number}."), &format!("\u{2002}{text}"));
            }
            Item(name, text) => {
                paragraph("\\keepn\\sa10\\fs20\\cf1", name, "");
                paragraph("\\li200\\sa130\\fs20\\cf2", "", text);
            }
            Safe(text) => {
                paragraph("\\li200\\sb60\\sa160\\fs20\\cf3", "Good to know: ", text);
            }
            Careful(text) => {
                paragraph("\\li200\\sb60\\sa160\\fs20\\cf4", "Be careful: ", text);
            }
        }
    }
    // A paragraph mark at the end would add an empty line.
    let end = out.trim_end().trim_end_matches("\\par").len();
    out.truncate(end);
    out.push('}');
    out
}

struct Tour<'a> {
    state: &'a WindowState,
    hwnd: Cell<HWND>,
    current: Cell<usize>,
}

#[cfg(test)]
pub fn stop_count() -> usize {
    STOPS.len()
}

/// Runs the tour and then shows the page from before.
pub unsafe fn show(state: &WindowState) {
    state.tutorial_offered.set(true);
    let view = state.view.get();
    let tour = Tour {
        state,
        hwnd: Cell::new(null_mut()),
        current: Cell::new(0),
    };
    load_system_dll("msftedit.dll");
    modal::register_class(TOUR_CLASS, tour_proc);
    let data = (&raw const tour).cast();
    let next = IDD_NEXT as i32;
    state.run_card(TOUR_CLASS, "Tutorial", "", data, &tour.hwnd, next);
    if state.marked_menu.take().is_some() {
        DrawMenuBar(state.hwnd.get());
    }
    state.show_view(view);
}

fn unite(a: Option<RECT>, b: RECT) -> Option<RECT> {
    Some(a.map_or(b, |a| RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }))
}

/// Place for a card of `size` that does not cover `target`. Above and below the target, the card
/// can be lower than `size`, but not lower than `min_height`. A large target gets the card in its
/// lower right corner.
fn place_beside(
    target: RECT,
    size: (i32, i32),
    client: (i32, i32),
    gap: i32,
    edge: i32,
    min_height: i32,
) -> RECT {
    let (w, h) = size;
    let center_x = (target.left + target.right - w) / 2;
    let center_y = (target.top + target.bottom - h) / 2;
    let below = client.1 - edge - target.bottom - gap;
    let above = target.top - gap - edge;
    let (left, top, height) = if below >= h {
        (center_x, target.bottom + gap, h)
    } else if above >= h {
        (center_x, target.top - gap - h, h)
    } else if target.right + gap + w <= client.0 - edge {
        (target.right + gap, center_y, h)
    } else if target.left - gap - w >= edge {
        (target.left - gap - w, center_y, h)
    } else if target.bottom - target.top < min_height && below.max(above) >= min_height {
        let top = if below >= above {
            target.bottom + gap
        } else {
            edge
        };
        (center_x, top, below.max(above))
    } else {
        (target.right - gap - w, target.bottom - gap - h, h)
    };
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + height,
    }
}

impl Tour<'_> {
    fn stop(&self) -> &'static Stop {
        &STOPS[self.current.get()]
    }

    unsafe fn item(&self, id: usize) -> HWND {
        GetDlgItem(self.hwnd.get(), id as i32)
    }

    fn px(&self, value: i32) -> i32 {
        scale(value, self.state.dpi.get())
    }

    unsafe fn create_controls(&self) {
        let hwnd = self.hwnd.get();
        let font = self.state.font.get();
        let base = WS_CHILD | WS_VISIBLE | WS_TABSTOP;
        let style = (ES_MULTILINE | ES_READONLY) as u32 | ES_DISABLENOSCROLL;
        let style = base | WS_VSCROLL | style;
        create_name(hwnd, "Explanation");
        let text = create_control("RichEdit50W", "", style, hwnd, IDD_TEXT, font);
        let style = HeaderStyle {
            gfx: &self.state.gfx,
            theme: &self.state.theme,
        };
        scroll::install(text, style, |palette| palette.window);
        for (id, label) in [(IDD_END, "Close"), (IDD_BACK, "Back"), (IDD_NEXT, "Next")] {
            create_control("BUTTON", label, base, hwnd, id, font);
        }
    }

    unsafe fn show_stop(&self, index: usize) {
        let state = self.state;
        // The first stop fades in instead.
        let is_open = IsWindowVisible(self.hwnd.get()) != 0;
        let _cover = is_open.then(|| state.cover()).flatten();
        self.current.set(index);
        let stop = self.stop();
        self.fill_text();
        set_text(self.hwnd.get(), &format!("Tutorial: {}", stop.title));
        let last = index + 1 == STOPS.len();
        set_text(self.item(IDD_NEXT), if last { "Finish" } else { "Next" });
        if index == 0 && GetFocus() == self.item(IDD_BACK) {
            SetFocus(self.item(IDD_NEXT));
        }
        EnableWindow(self.item(IDD_BACK), i32::from(index > 0));

        let menu = match stop.target {
            Menu(position) => Some(position),
            _ => None,
        };
        if state.marked_menu.replace(menu) != menu {
            DrawMenuBar(state.hwnd.get());
        }
        state.show_view(stop.view);
        state.place_modals();
        custom_draw::redraw_all(self.hwnd.get());
    }

    unsafe fn fill_text(&self) {
        let palette = self.state.theme.palette();
        let text = rich_text(self.stop(), self.state.gfx.text_family(), &palette);
        let text: Vec<u8> = text.bytes().chain([0]).collect();
        let format = SetText::default();
        let body = self.item(IDD_TEXT);
        SendMessageW(body, EM_SETBKGNDCOLOR, 0, palette.window as LPARAM);
        let (zoom, normal) = (self.state.dpi.get(), GetDpiForSystem());
        SendMessageW(body, EM_SETZOOM, zoom as WPARAM, normal as LPARAM);
        let format = &raw const format as WPARAM;
        SendMessageW(body, EM_SETTEXTEX, format, text.as_ptr() as LPARAM);
        modal::describe_dialog(self.hwnd.get(), self.stop().title);
    }

    /// Bounds of the visible controls of a stop, in client coordinates of the main window.
    unsafe fn target_rect(&self, stop: &Stop) -> Option<RECT> {
        let Controls(ids) = stop.target else {
            return None;
        };
        let main = self.state.hwnd.get();
        let mut bounds = None;
        for &id in ids {
            let control = GetDlgItem(main, id as i32);
            let mut rc: RECT = std::mem::zeroed();
            GetWindowRect(control, &mut rc);
            if IsWindowVisible(control) != 0 && rc.right > rc.left && rc.bottom > rc.top {
                MapWindowPoints(null_mut(), main, &mut rc as *mut RECT as *mut _, 2);
                bounds = unite(bounds, rc);
            }
        }
        bounds
    }

    /// Height of everything except the text.
    fn chrome(&self) -> i32 {
        self.px(MARGIN + TITLE_HEIGHT + 10 + 14 + BUTTON_HEIGHT + MARGIN)
    }

    /// The scroll bar is inside the right margin of the card.
    unsafe fn place_text(&self, top: i32, width: i32, height: i32) {
        let bar = GetSystemMetricsForDpi(SM_CXVSCROLL, self.state.dpi.get());
        let body = self.item(IDD_TEXT);
        place(body, self.px(MARGIN), top, width + bar, height);
    }

    unsafe fn text_height(&self, width: i32) -> i32 {
        // Too low for the text, so that the control has a scroll range.
        self.place_text(0, width, self.px(20));
        let mut info: SCROLLINFO = std::mem::zeroed();
        info.cbSize = size_of::<SCROLLINFO>() as u32;
        info.fMask = SIF_RANGE;
        GetScrollInfo(self.item(IDD_TEXT), SB_VERT, &mut info);
        info.nMax + self.px(4)
    }

    unsafe fn place_card(&self, card: &mut CardPlace) {
        let state = self.state;
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(state.hwnd.get(), &mut client);
        let width = self.px(CARD_WIDTH).min(card.space.0);
        let text_h = self.text_height(width - 2 * self.px(MARGIN));
        let height = text_h + self.chrome();
        let height = height.min(self.px(CARD_MAX_HEIGHT)).min(card.space.1);
        card.size = (width, height);
        let edge = self.px(12);
        match self.stop().target {
            Window => {}
            Controls(_) => {
                let Some(mut target) = self.target_rect(self.stop()) else {
                    return;
                };
                let space = self.px(4);
                target.left = (target.left - space).max(0);
                target.top = (target.top - space).max(0);
                target.right = (target.right + space).min(client.right);
                target.bottom = (target.bottom + space).min(client.bottom);
                let size = (client.right, client.bottom);
                let (gap, lowest) = (self.px(14), self.px(210));
                let place = place_beside(target, card.size, size, gap, edge, lowest);
                card.at = Some((place.left, place.top));
                card.size.1 = place.bottom - place.top;
                card.spotlight = Some(target);
            }
            Menu(position) => {
                let main = state.hwnd.get();
                let mut rc: RECT = std::mem::zeroed();
                GetMenuItemRect(main, GetMenu(main), position as u32, &mut rc);
                let mut at = POINT {
                    x: rc.left,
                    y: rc.top,
                };
                ScreenToClient(main, &mut at);
                card.at = Some((at.x, edge));
            }
        }
    }

    unsafe fn layout(&self) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let margin = self.px(MARGIN);
        let top = margin + self.px(TITLE_HEIGHT + 10);
        let button_h = self.px(BUTTON_HEIGHT);
        let button_y = rc.bottom - margin - button_h;
        let text_h = (button_y - self.px(14) - top).max(0);
        self.place_text(top, rc.right - 2 * margin, text_h);
        let mut right = rc.right - margin;
        for (id, width) in [(IDD_NEXT, 88), (IDD_BACK, 80), (IDD_END, 80)] {
            right -= self.px(width);
            place(self.item(id), right, button_y, self.px(width), button_h);
            right -= self.px(8);
        }
    }

    unsafe fn paint(&self, hdc: HDC) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let palette = self.state.theme.palette();
        let scale = Scale::of(self.state.dpi.get());
        let background = palette.window;
        let counter = format!("{} of {}", self.current.get() + 1, STOPS.len());
        self.state
            .gfx
            .paint(hdc, &rc, Some(background), background, &|p| {
                let margin = scale.px(MARGIN as f32);
                let (width, height) = (rc.right as f32, rc.bottom as f32);
                let title_h = scale.px(TITLE_HEIGHT as f32);
                let title = Rect::new(margin, margin, width - 2.0 * margin, title_h);
                let (font, ink) = (title_font(scale), palette.text);
                p.text(self.stop().title, title, font, Align::Left, ink);
                let button_h = scale.px(BUTTON_HEIGHT as f32);
                let line = Rect::new(margin, height - margin - button_h, width, button_h);
                p.text(&counter, line, scale.small(), Align::Left, palette.muted);
            });
    }

    /// Explains the part of the window that the user clicked.
    unsafe fn on_outside_click(&self, menu: usize, lparam: LPARAM) {
        let (x, y) = (i32::from(lparam as i16), i32::from((lparam >> 16) as i16));
        let mut found: Option<(usize, i64)> = None;
        for (index, stop) in STOPS.iter().enumerate() {
            let area = match stop.target {
                Menu(position) if menu == position as usize + 1 => 0,
                Controls(_) if menu == 0 => match self.target_rect(stop) {
                    Some(rc) if x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom => {
                        i64::from(rc.right - rc.left) * i64::from(rc.bottom - rc.top)
                    }
                    _ => continue,
                },
                _ => continue,
            };
            // The smallest part is the one that the user means.
            if found.is_none_or(|(_, smallest)| area < smallest) {
                found = Some((index, area));
            }
        }
        if let Some((index, _)) = found {
            self.show_stop(index);
        }
    }

    unsafe fn on_command(&self, id: usize) {
        let index = self.current.get();
        match id {
            IDD_BACK => self.show_stop(index.saturating_sub(1)),
            IDD_NEXT if index + 1 < STOPS.len() => self.show_stop(index + 1),
            IDD_NEXT | IDD_END => {
                self.state.close_card(self.hwnd.get());
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn tour_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        let tour = &*(create.lpCreateParams as *const Tour);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        tour.hwnd.set(hwnd);
        tour.create_controls();
        tour.show_stop(0);
        return 0;
    }
    // `show` keeps the value alive until WM_NCDESTROY.
    let Some(tour) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Tour).as_ref() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_CARD_PLACE => {
            tour.place_card(&mut *(lparam as *mut CardPlace));
            tour.layout();
            0
        }
        WM_SIZE => {
            tour.layout();
            0
        }
        WM_OUTSIDE_CLICK => {
            tour.on_outside_click(wparam, lparam);
            0
        }
        // The text holds its colors.
        WM_THEMECHANGED => {
            tour.show_stop(tour.current.get());
            0
        }
        WM_COMMAND if wparam >> 16 == 0 => {
            tour.on_command(wparam & 0xFFFF);
            0
        }
        WM_CLOSE => {
            tour.state.close_card(hwnd);
            0
        }
        DM_GETDEFID => modal::focused_button(hwnd),
        WM_ERASEBKGND => {
            tour.paint(wparam as HDC);
            1
        }
        WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
            let cd = &*(lparam as *const NMCUSTOMDRAW);
            let kind = match cd.hdr.idFrom {
                IDD_NEXT => ButtonKind::Primary,
                IDD_BACK => ButtonKind::Normal,
                IDD_END => ButtonKind::Quiet,
                _ => return 0,
            };
            let theme = &tour.state.theme;
            let background = Some(theme.palette().window);
            custom_draw::draw_button(cd, &tour.state.gfx, theme, look(kind, None), background)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            tour.hwnd.set(null_mut());
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::Theme;

    #[test]
    fn the_tour_explains_every_menu_item() {
        for (position, (menu, items)) in crate::ui::MENUS.iter().enumerate() {
            let stop = STOPS
                .iter()
                .find(|s| matches!(s.target, Menu(p) if p as usize == position))
                .unwrap_or_else(|| panic!("no stop for {menu}"));
            assert_eq!(stop.title, format!("{} menu", menu.replace('&', "")));
            for (_, label) in items.iter().filter(|(id, _)| *id != 0) {
                let label = label.split('\t').next().unwrap();
                let name = label
                    .replace("&&", "\n")
                    .replace('&', "")
                    .replace('\n', "&");
                let name = name.trim_end_matches("...");
                let mut items = stop.parts.iter();
                let found = items.any(|part| matches!(part, Item(n, _) if *n == name));
                assert!(found, "\"{name}\" is not explained in \"{}\"", stop.title);
            }
        }
    }

    #[test]
    fn the_card_stays_beside_its_target() {
        let (size, client) = ((400, 200), (1000, 700));
        let rc = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let at = |target| {
            let card = place_beside(target, size, client, 10, 12, 150);
            assert_eq!(card.right - card.left, 400);
            (card.left, card.top, card.bottom - card.top)
        };
        assert_eq!(at(rc(300, 0, 500, 40)), (200, 50, 200));
        assert_eq!(at(rc(300, 600, 500, 690)), (200, 390, 200));
        assert_eq!(at(rc(20, 60, 300, 690)), (310, 275, 200));
        assert_eq!(at(rc(700, 60, 990, 690)), (290, 275, 200));
        assert_eq!(at(rc(20, 60, 980, 690)), (570, 480, 200));
        // Both spaces are too low for the full card.
        let low = place_beside(rc(20, 180, 980, 300), size, (1000, 480), 10, 12, 150);
        assert_eq!((low.top, low.bottom), (310, 468));
    }

    #[test]
    fn rich_text_keeps_special_characters() {
        let stop = Stop {
            title: "Test",
            target: Window,
            view: View::Clean,
            parts: &[Text(r"C:\ {é}"), Heading("H"), Step("one"), Step("two")],
        };
        let text = rich_text(&stop, "Segoe UI", &Theme::new(true).palette());
        assert!(text.is_ascii());
        assert!(text.contains(r"C:\\ \{\u233?\}"));
        assert!(text.contains(r"{\b 1.}") && text.contains(r"{\b 2.}"));
    }
}
