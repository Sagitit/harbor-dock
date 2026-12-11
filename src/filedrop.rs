//! Things dragged onto the dock from Explorer, the desktop or Start: pinned where they're let
//! go, or (dropped on the Recycle Bin) moved to the Recycle Bin. Also the Recycle Bin's own
//! jobs: whether it holds anything, its icon, and emptying it.

use crate::config::PinnedApp;

/// One place on the dock, left to right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slot {
    /// An app icon (its index in the dock's items).
    Item(usize),
    /// The line between pinned and open apps.
    Divider,
    /// Room made for something being dragged in from outside.
    Gap,
    /// The line before the Recycle Bin.
    BinDivider,
}

/// The dock's order: pinned apps (with the gap for a drop among them), a divider, open apps,
/// then a divider and the Recycle Bin at the very end.
pub fn arrange(pinned: Vec<usize>, running: Vec<usize>, bin: Option<usize>, gap: Option<usize>) -> Vec<Slot> {
    let mut slots: Vec<Slot> = pinned.into_iter().map(Slot::Item).collect();
    if let Some(k) = gap {
        slots.insert(k.min(slots.len()), Slot::Gap);
    }
    if !slots.is_empty() && !running.is_empty() {
        slots.push(Slot::Divider);
    }
    slots.extend(running.into_iter().map(Slot::Item));
    if let Some(b) = bin {
        if !slots.is_empty() {
            slots.push(Slot::BinDivider);
        }
        slots.push(Slot::Item(b));
    }
    slots
}

/// Which pinned spot something dropped at `x` takes: the number of pinned icons left of it.
pub fn drop_slot(pinned_centres: &[f32], x: f32) -> usize {
    pinned_centres.iter().filter(|&&c| c < x).count()
}

/// Something dragged in, as Windows names it: how to open it (a file's path, or for other
/// things, like Start's apps, the shell's own name), and the name it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Dropped {
    pub parsing: String,
    pub display: String,
}

/// The shell's name for the folder of Start's apps (shell:AppsFolder).
const APPS_FOLDER_GUID: &str = "::{4234D49B-0245-4DF3-B780-3893943456E1}\\";

/// The shell's full name for an app in the Apps folder, from its app ID ("" stays "").
pub fn apps_item(id: &str) -> String {
    if id.is_empty() { String::new() } else { format!("{APPS_FOLDER_GUID}{id}") }
}

/// The pin a dropped thing becomes (None: nothing that can be opened).
pub fn pin_for(d: &Dropped) -> Option<PinnedApp> {
    let parsing = d.parsing.trim();
    if parsing.is_empty() {
        return None;
    }
    let path = match parsing.get(..APPS_FOLDER_GUID.len()) {
        Some(head) if head.eq_ignore_ascii_case(APPS_FOLDER_GUID) => format!("{}{}", crate::apps::APPS_FOLDER, &parsing[APPS_FOLDER_GUID.len()..]),
        _ => parsing.to_string(),
    };
    let mut name = d.display.trim().to_string();
    if name.is_empty() {
        name = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string();
    } else {
        // With file extensions shown, Explorer names "notepad.exe": the app is "notepad".
        let lower = name.to_ascii_lowercase();
        if let Some(ext) = [".exe", ".lnk", ".url"].iter().find(|e| lower.ends_with(*e) && lower.len() > e.len()) {
            name.truncate(name.len() - ext.len());
        }
    }
    Some(PinnedApp { name, path, ..PinnedApp::default() })
}

fn same_pin(a: &PinnedApp, b: &PinnedApp) -> bool {
    a.path.eq_ignore_ascii_case(&b.path) && a.args == b.args
}

/// `pinned` with `new` put in at `at`. Something already pinned moves there instead of showing
/// twice.
pub fn insert_pins(pinned: &[PinnedApp], new: Vec<PinnedApp>, at: usize) -> Vec<PinnedApp> {
    let mut adding: Vec<PinnedApp> = Vec::new();
    for p in new {
        if !adding.iter().any(|a| same_pin(a, &p)) {
            adding.push(p);
        }
    }
    let at = at.min(pinned.len());
    // The spot counts the pins before it that stay (ones moving there don't count).
    let moved_before = pinned[..at].iter().filter(|p| adding.iter().any(|a| same_pin(a, p))).count();
    let out_at = at - moved_before;
    let mut out: Vec<PinnedApp> = pinned.iter().filter(|p| !adding.iter().any(|a| same_pin(a, p))).cloned().collect();
    let at = out_at.min(out.len());
    out.splice(at..at, adding);
    out
}

/// A real file or folder on a drive or share (only those can go to the Recycle Bin).
pub fn is_file_path(p: &str) -> bool {
    // A real name never holds a wildcard; Windows' delete would take every match.
    if p.contains(['*', '?']) {
        return false;
    }
    let b = p.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')) || (p.starts_with(r"\\") && !p.starts_with(r"\\?\") && p.len() > 2)
}

/// Paths as Windows' file operations want them: each ended by a nul, and one more at the end.
pub fn path_list(paths: &[String]) -> Vec<u16> {
    let mut list: Vec<u16> = Vec::new();
    for p in paths {
        list.extend(p.encode_utf16());
        list.push(0);
    }
    list.push(0);
    list
}

// ---------------------------------------------------------------- Windows

use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// The Recycle Bin, as the shell opens it.
pub const BIN_PATH: &str = "shell:RecycleBinFolder";

/// What the drag's source lets the dock do with it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Allowed {
    pub pin: bool,
    pub recycle: bool,
}

/// What the dock does with something dragged over it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DropAction {
    Nothing,
    Pin,
    Recycle,
}

/// The things in a drag, as the shell names them.
fn read_items(data: &IDataObject) -> Vec<Dropped> {
    let items = shell_items(data);
    if items.is_empty() { file_list(data) } else { items }
}

/// Plain file paths (CF_HDROP), for apps that drag only those (no shell item list).
fn file_list(data: &IDataObject) -> Vec<Dropped> {
    let mut out = Vec::new();
    unsafe {
        let format = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        let Ok(mut medium) = data.GetData(&format) else { return out };
        let drop = HDROP(medium.u.hGlobal.0);
        let n = DragQueryFileW(drop, u32::MAX, None);
        for i in 0..n.min(256) {
            let len = DragQueryFileW(drop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            let got = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
            let path = String::from_utf16_lossy(&buf[..got.min(len)]);
            if !path.is_empty() {
                let display = path.rsplit('\\').next().unwrap_or(&path).to_string();
                out.push(Dropped { parsing: path, display });
            }
        }
        ReleaseStgMedium(&mut medium);
    }
    out
}

fn shell_items(data: &IDataObject) -> Vec<Dropped> {
    let mut out = Vec::new();
    unsafe {
        let Ok(array) = SHCreateShellItemArrayFromDataObject::<_, IShellItemArray>(data) else { return out };
        let n = array.GetCount().unwrap_or(0);
        for i in 0..n.min(256) {
            let Ok(item) = array.GetItemAt(i) else { continue };
            let mut parsing = item_name(&item, SIGDN_DESKTOPABSOLUTEPARSING);
            // Start's apps (Xbox…) are named by their bare app ID: say they're in the Apps
            // folder, or the pin couldn't be opened.
            let in_apps = item.GetParent().is_ok_and(|p| item_name(&p, SIGDN_DESKTOPABSOLUTEPARSING).eq_ignore_ascii_case(APPS_FOLDER_GUID.trim_end_matches('\\')));
            if in_apps {
                parsing = apps_item(&item_name(&item, SIGDN_PARENTRELATIVEPARSING));
            }
            if !parsing.is_empty() {
                out.push(Dropped { parsing, display: item_name(&item, SIGDN_NORMALDISPLAY) });
            }
        }
    }
    out
}

/// One of a shell item's names ("" if it has none of that kind).
fn item_name(item: &IShellItem, kind: SIGDN) -> String {
    unsafe {
        match item.GetDisplayName(kind) {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            }
            Err(_) => String::new(),
        }
    }
}

/// The dock window's drop target: asks the dock what a drag over it would do, and does it.
#[implement(IDropTarget)]
struct Target {
    hwnd: HWND,
    /// Shows the dragged picture over the dock, as Explorer does over its own windows.
    helper: Option<IDropTargetHelper>,
    items: std::cell::RefCell<Vec<Dropped>>,
}

impl Target {
    fn client(&self, pt: &POINTL) -> (f32, f32) {
        let mut p = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(self.hwnd, &mut p);
        }
        (p.x as f32, p.y as f32)
    }

    /// Asks the dock and turns its answer into the effect Windows shows (only one the source
    /// allows).
    fn ask(&self, pt: &POINTL, allowed: DROPEFFECT, drop: bool) -> (DropAction, DROPEFFECT) {
        let (x, y) = self.client(pt);
        let items = self.items.borrow().clone();
        // What the source lets the dock do: the dock only offers (and does) those.
        let may = Allowed {
            pin: effect_for(DropAction::Pin, allowed) != DROPEFFECT_NONE,
            recycle: effect_for(DropAction::Recycle, allowed) != DROPEFFECT_NONE,
        };
        let mut action = DropAction::Nothing;
        let asked = crate::with_dock(self.hwnd, |d| action = if drop { d.drop_here(&items, may) } else { d.drop_over(x, y, &items, may) });
        if !asked {
            action = DropAction::Nothing;
        }
        (action, effect_for(action, allowed))
    }
}

/// The effect Windows is told for an action, only one the source allows. Recycling takes the
/// file away, so it needs the source to allow a move (a copy-only source keeps its file).
pub fn effect_for(action: DropAction, allowed: DROPEFFECT) -> DROPEFFECT {
    let wanted: &[DROPEFFECT] = match action {
        DropAction::Nothing => &[],
        DropAction::Pin => &[DROPEFFECT_LINK, DROPEFFECT_COPY],
        DropAction::Recycle => &[DROPEFFECT_MOVE],
    };
    wanted.iter().copied().find(|e| allowed.0 & e.0 != 0).unwrap_or(DROPEFFECT_NONE)
}

/// Things that can go to the Recycle Bin: real files on drives that have one (not network
/// shares, where Windows would delete them for good).
pub fn recyclable(items: &[Dropped]) -> bool {
    !items.is_empty() && items.iter().all(|d| is_file_path(&d.parsing) && has_bin(&d.parsing))
}

fn has_bin(path: &str) -> bool {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    let b = path.as_bytes();
    if b.len() < 3 || b[1] != b':' {
        return false;
    }
    let root = HSTRING::from(&path[..3]);
    // DRIVE_FIXED = 3, DRIVE_REMOVABLE = 2.
    if !matches!(unsafe { GetDriveTypeW(&root) }, 2 | 3) {
        return false;
    }
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    unsafe { SHQueryRecycleBinW(&root, &mut info) }.is_ok()
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Option<&IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        *self.items.borrow_mut() = data.map(read_items).unwrap_or_default();
        unsafe {
            let allowed = if effect.is_null() { DROPEFFECT_NONE } else { *effect };
            let (_, e) = self.ask(pt, allowed, false);
            if !effect.is_null() {
                *effect = e;
            }
            if let (Some(h), Some(data)) = (&self.helper, data) {
                let _ = h.DragEnter(self.hwnd, data, &POINT { x: pt.x, y: pt.y }, e);
            }
        }
        Ok(())
    }

    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            let allowed = if effect.is_null() { DROPEFFECT_NONE } else { *effect };
            let (_, e) = self.ask(pt, allowed, false);
            if !effect.is_null() {
                *effect = e;
            }
            if let Some(h) = &self.helper {
                let _ = h.DragOver(&POINT { x: pt.x, y: pt.y }, e);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.items.borrow_mut().clear();
        // Busy (in the middle of something): close the gap as soon as it's free.
        if !crate::with_dock(self.hwnd, |d| d.drop_leave()) {
            unsafe {
                let _ = PostMessageW(self.hwnd, crate::dock::WM_APP_DROP_LEAVE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(h) = &self.helper {
            unsafe {
                let _ = h.DragLeave();
            }
        }
        Ok(())
    }

    fn Drop(&self, data: Option<&IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        if let Some(data) = data {
            *self.items.borrow_mut() = read_items(data);
        }
        unsafe {
            let allowed = if effect.is_null() { DROPEFFECT_NONE } else { *effect };
            let (action, e) = self.ask(pt, allowed, true);
            if let (Some(h), Some(data)) = (&self.helper, data) {
                let _ = h.Drop(data, &POINT { x: pt.x, y: pt.y }, e);
            }
            if !effect.is_null() {
                // Recycled by the dock itself: the source must not delete them too (the shell's
                // "optimized move"), so it's told nothing happened at its end.
                *effect = if action == DropAction::Recycle { DROPEFFECT_NONE } else { e };
            }
        }
        self.items.borrow_mut().clear();
        Ok(())
    }
}

/// Lets things be dragged onto a dock window (once per window).
pub fn register(hwnd: HWND) {
    unsafe {
        // Once for the dock's thread (every dock window shares it).
        thread_local!(static OLE: () = unsafe {
            let _ = OleInitialize(None);
        });
        OLE.with(|_| {});
        let helper: Option<IDropTargetHelper> = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok();
        let target: IDropTarget = Target { hwnd, helper, items: Default::default() }.into();
        if let Err(e) = RegisterDragDrop(hwnd, &target) {
            crate::health::log(&format!("dragging onto the dock couldn't start: {}", e.message()));
        }
    }
}

/// Before a dock window goes away.
pub fn unregister(hwnd: HWND) {
    unsafe {
        let _ = RevokeDragDrop(hwnd);
    }
}

/// Whether the Recycle Bin holds anything (None: Windows couldn't say).
pub fn bin_full() -> Option<bool> {
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) }.ok()?;
    Some(info.i64NumItems > 0)
}

/// Windows' own Recycle Bin picture, empty or full, as premultiplied BGRA.
pub fn bin_icon(full: bool, size: i32) -> Option<(Vec<u8>, u32, u32)> {
    stock_icon(if full { SIID_RECYCLERFULL } else { SIID_RECYCLER }, size)
}

pub fn stock_icon(id: SHSTOCKICONID, size: i32) -> Option<(Vec<u8>, u32, u32)> {
    unsafe {
        let mut info = SHSTOCKICONINFO { cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        SHGetStockIconInfo(id, SHGSI_ICONLOCATION, &mut info).ok()?;
        let len = info.szPath.iter().position(|&c| c == 0).unwrap_or(info.szPath.len());
        let file = HSTRING::from_wide(&info.szPath[..len]).ok()?;
        let size = size.clamp(16, 256) as u32;
        let mut icon = HICON::default();
        if SHDefExtractIconW(&file, info.iIcon, 0, Some(&mut icon), None, size | (16 << 16)).is_err() || icon.is_invalid() {
            return None;
        }
        let pixels = crate::tray::icon_raw(icon);
        let _ = DestroyIcon(icon);
        pixels
    }
}

/// Moves files to the Recycle Bin, on a thread of its own (Windows may show its progress, or
/// ask about a file too big for the bin), then has `hwnd` look at the bin again.
pub fn recycle(paths: Vec<String>, hwnd: HWND) {
    // All of them or none: never part of what was dropped.
    if paths.is_empty() || !paths.iter().all(|p| is_file_path(p) && has_bin(p)) {
        return;
    }
    let hwnd = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let from = path_list(&paths);
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(from.as_ptr()),
            // To the Recycle Bin; if one can't go there (too big for it), Windows asks before
            // deleting it for good.
            fFlags: (FOF_ALLOWUNDO.0 | FOF_WANTNUKEWARNING.0) as u16,
            ..Default::default()
        };
        let _ = SHFileOperationW(&mut op);
        let _ = PostMessageW(HWND(hwnd as *mut _), crate::dock::WM_APP_BIN, WPARAM(0), LPARAM(0));
        if com {
            CoUninitialize();
        }
    });
}

/// Empties the Recycle Bin, after Windows' own "Are you sure?" (on a thread of its own, so the
/// dock carries on meanwhile).
pub fn empty_bin(hwnd: HWND) {
    let hwnd = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let _ = SHEmptyRecycleBinW(HWND::default(), PCWSTR::null(), 0);
        let _ = PostMessageW(HWND(hwnd as *mut _), crate::dock::WM_APP_BIN, WPARAM(0), LPARAM(0));
        if com {
            CoUninitialize();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(path: &str) -> PinnedApp {
        PinnedApp { name: path.into(), path: path.into(), ..PinnedApp::default() }
    }

    #[test]
    fn the_bin_comes_last_after_its_own_divider() {
        use Slot::*;
        assert_eq!(arrange(vec![0, 1], vec![2], Some(3), None), vec![Item(0), Item(1), Divider, Item(2), BinDivider, Item(3)]);
        assert_eq!(arrange(vec![0], vec![], Some(1), None), vec![Item(0), BinDivider, Item(1)]);
        assert_eq!(arrange(vec![], vec![], Some(0), None), vec![Item(0)]);
        assert_eq!(arrange(vec![0], vec![1], None, None), vec![Item(0), Divider, Item(1)]);
    }

    #[test]
    fn a_drop_makes_room_among_the_pinned_apps() {
        use Slot::*;
        assert_eq!(arrange(vec![0, 1], vec![2], None, Some(1)), vec![Item(0), Gap, Item(1), Divider, Item(2)]);
        assert_eq!(arrange(vec![0, 1], vec![2], Some(3), Some(9)), vec![Item(0), Item(1), Gap, Divider, Item(2), BinDivider, Item(3)]);
        // Nothing pinned yet: the gap alone, then the open apps after a divider.
        assert_eq!(arrange(vec![], vec![0], None, Some(0)), vec![Gap, Divider, Item(0)]);
    }

    #[test]
    fn the_drop_spot_is_the_number_of_pinned_icons_left_of_the_mouse() {
        let centres = [100.0, 160.0, 220.0];
        assert_eq!(drop_slot(&centres, 50.0), 0);
        assert_eq!(drop_slot(&centres, 130.0), 1);
        assert_eq!(drop_slot(&centres, 221.0), 3);
        assert_eq!(drop_slot(&[], 10.0), 0);
    }

    #[test]
    fn files_shortcuts_and_apps_become_pins_named_without_extensions() {
        let d = |p: &str, n: &str| Dropped { parsing: p.into(), display: n.into() };
        let notepad = pin_for(&d(r"C:\Windows\notepad.exe", "notepad.exe")).unwrap();
        assert_eq!((notepad.name.as_str(), notepad.path.as_str()), ("notepad", r"C:\Windows\notepad.exe"));
        let link = pin_for(&d(r"C:\Users\Public\Desktop\Steam.lnk", "Steam")).unwrap();
        assert_eq!((link.name.as_str(), link.path.as_str()), ("Steam", r"C:\Users\Public\Desktop\Steam.lnk"));
        // Shown with no name: the file's own name.
        let doc = pin_for(&d(r"D:\Notes\plan.txt", "")).unwrap();
        assert_eq!(doc.name, "plan.txt");
        assert!(pin_for(&d("", "Nothing")).is_none());
    }

    #[test]
    fn start_apps_become_apps_folder_pins() {
        let calc = Dropped { parsing: format!("{APPS_FOLDER_GUID}Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), display: "Calculator".into() };
        let p = pin_for(&calc).unwrap();
        assert_eq!(p.path, r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        assert_eq!(p.name, "Calculator");
        // The shell may give the folder's name in lower case.
        let lower = Dropped { parsing: format!("{}X!App", APPS_FOLDER_GUID.to_lowercase()), display: "X".into() };
        assert_eq!(pin_for(&lower).unwrap().path, r"shell:AppsFolder\X!App");
    }

    #[test]
    fn an_app_id_from_the_apps_folder_becomes_an_apps_folder_pin() {
        let id = "Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App";
        let pin = pin_for(&Dropped { parsing: apps_item(id), display: "XBOX".into() }).unwrap();
        assert_eq!(pin.path, format!(r"shell:AppsFolder\{id}"));
        assert_eq!(pin.name, "XBOX");
        assert_eq!(apps_item(""), "");
    }

    #[test]
    fn dropped_pins_go_in_at_the_spot_and_duplicates_move() {
        let list = vec![pin("a"), pin("b"), pin("c")];
        let paths = |v: Vec<PinnedApp>| v.into_iter().map(|p| p.path).collect::<Vec<_>>();
        assert_eq!(paths(insert_pins(&list, vec![pin("x")], 1)), ["a", "x", "b", "c"]);
        assert_eq!(paths(insert_pins(&list, vec![pin("x"), pin("y")], 99)), ["a", "b", "c", "x", "y"]);
        // "a" is already pinned: it moves to the spot (counted without its old place).
        assert_eq!(paths(insert_pins(&list, vec![pin("A")], 2)), ["b", "A", "c"]);
        assert_eq!(paths(insert_pins(&list, vec![pin("c")], 0)), ["c", "a", "b"]);
        // The same thing twice in one drop: once.
        assert_eq!(paths(insert_pins(&list, vec![pin("x"), pin("X")], 0)), ["x", "a", "b", "c"]);
    }

    #[test]
    fn only_real_files_can_be_recycled() {
        assert!(is_file_path(r"C:\Users\me\file.txt"));
        assert!(is_file_path(r"\\server\share\file.txt"));
        assert!(!is_file_path(r"shell:AppsFolder\X!App"));
        assert!(!is_file_path("::{645FF040-5081-101B-9F08-00AA002F954E}"));
        assert!(!is_file_path(""));
    }

    /// What a drag of a Start app gives the dock (run by hand: needs the Xbox app installed).
    #[test]
    #[ignore]
    fn a_start_app_drag_reads_as_a_pin() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let item: IShellItem = SHCreateItemFromParsingName(w!("shell:AppsFolder\\Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App"), None).unwrap();
            let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).unwrap();
            let items = read_items(&data);
            println!("{items:?}");
            let pin = pin_for(&items[0]).unwrap();
            println!("{pin:?}");
            assert_eq!(pin.path, r"shell:AppsFolder\Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App");
        }
    }

    #[test]
    fn wildcards_never_reach_the_recycle_bin() {
        assert!(!is_file_path(r"C:\Users\me\*"));
        assert!(!is_file_path(r"C:\Users\me\file?.txt"));
        assert!(!is_file_path(r"\\?\C:\file.txt"));
    }

    #[test]
    fn dropping_pins_back_where_they_were_keeps_the_order() {
        let list = vec![pin("a"), pin("b"), pin("c")];
        let paths = |v: Vec<PinnedApp>| v.into_iter().map(|p| p.path).collect::<Vec<_>>();
        // a and b dropped just after b (spot 2): unchanged.
        assert_eq!(paths(insert_pins(&list, vec![pin("a"), pin("b")], 2)), ["a", "b", "c"]);
        // a and c dropped at the start: a, c, b.
        assert_eq!(paths(insert_pins(&list, vec![pin("a"), pin("c")], 0)), ["a", "c", "b"]);
    }

    #[test]
    fn recycling_needs_the_source_to_allow_a_move() {
        assert_eq!(effect_for(DropAction::Recycle, DROPEFFECT_COPY | DROPEFFECT_LINK), DROPEFFECT_NONE);
        assert_eq!(effect_for(DropAction::Recycle, DROPEFFECT_COPY | DROPEFFECT_MOVE), DROPEFFECT_MOVE);
        assert_eq!(effect_for(DropAction::Pin, DROPEFFECT_COPY), DROPEFFECT_COPY);
        assert_eq!(effect_for(DropAction::Pin, DROPEFFECT_MOVE), DROPEFFECT_NONE);
        assert_eq!(effect_for(DropAction::Nothing, DROPEFFECT_MOVE), DROPEFFECT_NONE);
    }

    #[test]
    fn path_lists_end_with_two_nuls() {
        let list = path_list(&[r"C:\a".into(), r"C:\b".into()]);
        let expected: Vec<u16> = "C:\\a\0C:\\b\0\0".encode_utf16().collect();
        assert_eq!(list, expected);
    }
}
