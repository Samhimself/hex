use std::thread;
use std::time::{Duration, Instant};

use color_eyre::eyre::{Result, eyre};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};

use super::{
    CLIPBOARD_RESTORE_DELAY, Paster, RestoreDecision, TextEntry, capture_clipboard, note_paste,
    restore_clipboard, write_clipboard_text,
};
use crate::{accessibility, dictation::context::frontmost_pid, keyboard};

impl Paster {
    pub(crate) fn transform_typed_text(&mut self) -> Result<String> {
        if !crate::labs::typed_text() {
            return Err(eyre!("Transform typed text is off in Settings › Labs"));
        }
        super::ensure_keystroke_access()?;
        let pid = frontmost_pid().ok_or_else(|| eyre!("no app has a focused text field"))?;
        let field = accessibility::focused_text_element(pid)
            .ok_or_else(|| eyre!("focus a non-password text field and try again"))?;
        let still_focused = || frontmost_pid() == Some(pid) && field.is_still_focused(pid);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !crate::suppression::keyboard_is_neutral() {
            if Instant::now() >= deadline {
                return Err(eyre!("release the shortcut keys and try again"));
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.settle.wait();
        if !still_focused() {
            return Err(eyre!("the focused text field changed"));
        }
        let has_selection = field
            .has_selection()
            .ok_or_else(|| eyre!("the selection changed"))?;
        self.prepared_clipboard = None;
        self.continuation.clear();
        let mut owned = self.clipboard.changeCount();
        let original = {
            let mut restore = self
                .clipboard_restore
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match restore.take_pending(|count| *count == owned) {
                Some(original) => original,
                None => capture_clipboard(&self.clipboard)?,
            }
        };
        let result = (|| {
            if !still_focused() || self.clipboard.changeCount() != owned {
                return Err(eyre!("the focused field or clipboard changed"));
            }
            if !has_selection {
                keyboard::post_command('a')?;
                thread::sleep(Duration::from_millis(30));
            }
            let selected = copy_text(&self.clipboard, &mut owned, &still_focused)?;
            let replacement = crate::typed_text::clean(&selected)?;
            if !still_focused() || self.clipboard.changeCount() != owned {
                return Err(eyre!(
                    "the focused field or clipboard changed; nothing was replaced"
                ));
            }
            if replacement == selected {
                return Ok((selected, false));
            }
            if copy_text(&self.clipboard, &mut owned, &still_focused)? != selected
                || !still_focused()
                || self.clipboard.changeCount() != owned
            {
                return Err(eyre!("the selection changed; nothing was replaced"));
            }
            let written = write_clipboard_text(&self.clipboard, &replacement, TextEntry::Paste);
            owned = self.clipboard.changeCount();
            written?;
            if !still_focused() || self.clipboard.changeCount() != owned {
                return Err(eyre!(
                    "the focused field or clipboard changed; nothing was replaced"
                ));
            }
            note_paste();
            keyboard::post_command('v')?;
            self.settle.posted(Instant::now());
            Ok((replacement, true))
        })();
        if self.clipboard.changeCount() == owned {
            if matches!(&result, Ok((_, true))) {
                let restore = self.clipboard_restore.clone();
                let generation = restore.lock().unwrap_or_else(|e| e.into_inner()).register(
                    Some(original),
                    owned,
                    owned,
                );
                thread::spawn(move || {
                    thread::sleep(CLIPBOARD_RESTORE_DELAY);
                    let clipboard = NSPasteboard::generalPasteboard();
                    let mut restore = restore.lock().unwrap_or_else(|e| e.into_inner());
                    if let RestoreDecision::Restore(original) = restore
                        .decide_restore(generation, |count| clipboard.changeCount() == *count)
                        && let Err(error) = restore_clipboard(&clipboard, &original)
                    {
                        tracing::warn!(%error, "could not restore clipboard after typed-text cleanup");
                    }
                });
            } else if let Err(error) = restore_clipboard(&self.clipboard, &original) {
                tracing::warn!(%error, "could not restore clipboard after typed-text cleanup");
            }
        }
        result.map(|(text, _)| text)
    }
}

fn copy_text(
    clipboard: &NSPasteboard,
    owned: &mut isize,
    focused: impl Fn() -> bool,
) -> Result<String> {
    if !focused() || clipboard.changeCount() != *owned {
        return Err(eyre!("the focused field or clipboard changed"));
    }
    keyboard::post_command('c')?;
    let deadline = Instant::now() + Duration::from_millis(650);
    loop {
        let count = clipboard.changeCount();
        if count != *owned {
            if !focused() {
                return Err(eyre!("the focused field changed"));
            }
            *owned = count;
            return clipboard
                .stringForType(unsafe { NSPasteboardTypeString })
                .map(|text| text.to_string())
                .ok_or_else(|| eyre!("the selection could not be copied as text"));
        }
        if Instant::now() >= deadline {
            return Err(eyre!("the focused field has no text to clean"));
        }
        thread::sleep(Duration::from_millis(25));
    }
}
