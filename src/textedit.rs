//! A one-line text box's text, caret and selection (what Settings' text boxes edit), and
//! the clipboard.

/// The text, and where the caret and the other end of the selection are (in characters).
#[derive(Clone, Debug, PartialEq)]
pub struct TextEdit {
    chars: Vec<char>,
    caret: usize,
    anchor: usize,
}

impl TextEdit {
    /// Starts with the caret at the end.
    pub fn new(text: &str) -> TextEdit {
        let chars: Vec<char> = text.chars().collect();
        let n = chars.len();
        TextEdit { chars, caret: n, anchor: n }
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    /// The selection's start and end (equal: nothing selected).
    pub fn selection(&self) -> (usize, usize) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }

    pub fn selected(&self) -> String {
        let (a, b) = self.selection();
        self.chars[a..b].iter().collect()
    }

    /// The text up to character `n` (to measure where the caret goes).
    pub fn before(&self, n: usize) -> String {
        self.chars[..n.min(self.chars.len())].iter().collect()
    }

    fn take_selection(&mut self) {
        let (a, b) = self.selection();
        self.chars.drain(a..b);
        self.caret = a;
        self.anchor = a;
    }

    /// Types `s` over the selection (line breaks and tabs become spaces: it's one line).
    pub fn insert(&mut self, s: &str) {
        self.take_selection();
        let mut prev_cr = false;
        for ch in s.chars() {
            let c = match ch {
                '\n' if prev_cr => {
                    prev_cr = false;
                    continue;
                }
                '\r' | '\n' | '\t' => ' ',
                c if c.is_control() => continue,
                c => c,
            };
            prev_cr = ch == '\r';
            self.chars.insert(self.caret, c);
            self.caret += 1;
        }
        self.anchor = self.caret;
    }

    pub fn backspace(&mut self) {
        if self.caret != self.anchor {
            self.take_selection();
        } else if self.caret > 0 {
            self.caret -= 1;
            self.chars.remove(self.caret);
            self.anchor = self.caret;
        }
    }

    pub fn delete(&mut self) {
        if self.caret != self.anchor {
            self.take_selection();
        } else if self.caret < self.chars.len() {
            self.chars.remove(self.caret);
        }
    }

    fn go(&mut self, to: usize, extend: bool) {
        self.caret = to.min(self.chars.len());
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// Left arrow (with Shift: `extend` the selection). Without Shift a selection collapses to
    /// its start.
    pub fn left(&mut self, extend: bool) {
        let (a, b) = self.selection();
        if !extend && a != b {
            self.go(a, false);
        } else {
            self.go(self.caret.saturating_sub(1), extend);
        }
    }

    pub fn right(&mut self, extend: bool) {
        let (a, b) = self.selection();
        if !extend && a != b {
            self.go(b, false);
        } else {
            self.go(self.caret + 1, extend);
        }
    }

    pub fn home(&mut self, extend: bool) {
        self.go(0, extend);
    }

    pub fn end(&mut self, extend: bool) {
        self.go(self.chars.len(), extend);
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.chars.len();
    }

    /// Puts the caret at character `n` (a click).
    pub fn place(&mut self, n: usize, extend: bool) {
        self.go(n, extend);
    }

    pub fn cut(&mut self) -> String {
        let s = self.selected();
        self.take_selection();
        s
    }
}

/// The clipboard's text, if it has any. Read on another thread: an app that makes its
/// clipboard text only when asked (and is busy) could otherwise hold up the dock for up to
/// 30 s; after half a second it's given up on.
pub fn clipboard_text() -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read_clipboard());
    });
    rx.recv_timeout(std::time::Duration::from_millis(500)).ok().flatten()
}

fn read_clipboard() -> Option<String> {
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    unsafe {
        OpenClipboard(None).ok()?;
        let text = (|| {
            let h: HANDLE = GetClipboardData(13 /* CF_UNICODETEXT */).ok()?;
            let g = HGLOBAL(h.0);
            // Never past the end of the data, even if the text isn't ended as it should be.
            let max = GlobalSize(g) / 2;
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let mut n = 0;
            while n < max && *p.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            let _ = GlobalUnlock(g);
            Some(s)
        })();
        let _ = CloseClipboard();
        text
    }
}

/// Puts `s` on the clipboard.
/// True if it worked (another program may be holding the clipboard).
pub fn set_clipboard(owner: windows::Win32::Foundation::HWND, s: &str) -> bool {
    write_clipboard(owner, s, None)
}

/// Puts a support report on the current clipboard, excluding it from Windows history and sync.
pub fn set_local_clipboard(owner: windows::Win32::Foundation::HWND, s: &str) -> bool {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    use windows::core::w;
    let exclude = unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
    exclude != 0 && write_clipboard(owner, s, Some(exclude))
}

fn write_clipboard(owner: windows::Win32::Foundation::HWND, s: &str, exclude: Option<u32>) -> bool {
    use windows::Win32::System::DataExchange::*;
    let wide: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    unsafe {
        if OpenClipboard(owner).is_err() {
            return false;
        }
        // Set the exclusion marker first so failure cannot expose the report to sync.
        let done = EmptyClipboard().is_ok()
            && exclude.is_none_or(|format| put_clipboard_data(format, &[0u8]))
            && put_clipboard_data(13 /* CF_UNICODETEXT */, &wide);
        let _ = CloseClipboard();
        done
    }
}

/// The caller has opened the clipboard. Windows takes ownership of a successful allocation.
fn put_clipboard_data<T: Copy>(format: u32, data: &[T]) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::SetClipboardData;
    use windows::Win32::System::Memory::*;
    let bytes = std::mem::size_of_val(data);
    unsafe {
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else { return false };
        let p = GlobalLock(mem).cast::<u8>();
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), p, bytes);
            let _ = GlobalUnlock(mem);
            if SetClipboardData(format, HANDLE(mem.0)).is_ok() {
                return true;
            }
        }
        let _ = GlobalFree(mem);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_goes_at_the_caret() {
        let mut t = TextEdit::new("Lon");
        t.insert("don");
        assert_eq!(t.text(), "London");
        t.home(false);
        t.insert("New ");
        assert_eq!(t.text(), "New London");
        assert_eq!(t.caret(), 4);
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut t = TextEdit::new("Paris");
        t.select_all();
        t.insert("Oslo");
        assert_eq!(t.text(), "Oslo");
        assert_eq!(t.selection(), (4, 4));
    }

    #[test]
    fn backspace_and_delete() {
        let mut t = TextEdit::new("AAPL, MSFT");
        t.backspace();
        assert_eq!(t.text(), "AAPL, MSF");
        t.home(false);
        t.delete();
        assert_eq!(t.text(), "APL, MSF");
        t.backspace(); // nothing before the caret
        assert_eq!(t.text(), "APL, MSF");
    }

    #[test]
    fn shift_arrows_select_and_cut_takes_it() {
        let mut t = TextEdit::new("Dubai");
        t.home(false);
        t.right(true);
        t.right(true);
        assert_eq!(t.selected(), "Du");
        assert_eq!(t.cut(), "Du");
        assert_eq!(t.text(), "bai");
        t.end(false);
        t.left(false);
        assert_eq!(t.caret(), 2);
    }

    #[test]
    fn arrows_without_shift_drop_the_selection() {
        let mut t = TextEdit::new("Rome");
        t.select_all();
        t.left(false);
        assert_eq!(t.selection(), (0, 0));
        t.select_all();
        t.right(false);
        assert_eq!(t.selection(), (4, 4));
    }

    #[test]
    fn non_ascii_is_one_character() {
        let mut t = TextEdit::new("Zürich");
        t.end(false);
        t.left(false);
        t.left(false);
        t.left(false);
        t.left(false);
        t.backspace();
        assert_eq!(t.text(), "Zrich");
    }

    #[test]
    fn pasted_lines_become_one() {
        let mut t = TextEdit::new("");
        t.insert("AAPL\r\nMSFT\t");
        assert_eq!(t.text(), "AAPL MSFT ");
    }
}
