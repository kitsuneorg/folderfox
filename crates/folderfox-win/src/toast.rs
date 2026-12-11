//! Messages of Windows (toasts).
//!
//! The process gets no AppUserModelID of its own: with one, a window would no
//! longer belong to the icon the user pinned to the taskbar. The toasts go
//! out under an ID that is only registered by name.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::sync::{Mutex, OnceLock};

use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
use windows::core::{HSTRING, IInspectable, h};

const ID: &str = "kitsuneorg.FolderFox";
/// How many stay clickable.
const KEPT: usize = 20;

type OnClick = Box<dyn Fn(OsString) + Send + Sync>;
static ON_CLICK: OnceLock<OnClick> = OnceLock::new();
static SHOWN: Mutex<VecDeque<ToastNotification>> = Mutex::new(VecDeque::new());

/// Called on a thread of Windows with the `target` of the toast. Set once.
pub fn on_click(f: impl Fn(OsString) + Send + Sync + 'static) {
    let _ = ON_CLICK.set(Box::new(f));
}

/// Shows a silent toast; what it opens is `target`.
pub fn show(title: &str, body: &str, target: &OsStr) {
    let (title, body, target) = (HSTRING::from(title), HSTRING::from(body), target.to_os_string());
    crate::sta::post(move |_| {
        let _ = try_show(&title, &body, target);
    });
}

fn try_show(title: &HSTRING, body: &HSTRING, target: OsString) -> windows::core::Result<()> {
    let name = HSTRING::from("FolderFox");
    let key = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{ID}"));
    // SAFETY: the value is the text with its terminating zero, in bytes.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &key,
            h!("DisplayName"),
            REG_SZ.0,
            Some(name.as_ptr().cast()),
            (name.len() as u32 + 1) * 2,
        )
        .ok()?;
    }
    let doc = XmlDocument::new()?;
    let toast = doc.CreateElement(h!("toast"))?;
    doc.AppendChild(&toast)?;
    let visual = doc.CreateElement(h!("visual"))?;
    toast.AppendChild(&visual)?;
    let binding = doc.CreateElement(h!("binding"))?;
    binding.SetAttribute(h!("template"), h!("ToastGeneric"))?;
    visual.AppendChild(&binding)?;
    for text in [title, body] {
        let line = doc.CreateElement(h!("text"))?;
        line.SetInnerText(text)?;
        binding.AppendChild(&line)?;
    }
    let audio = doc.CreateElement(h!("audio"))?;
    audio.SetAttribute(h!("silent"), h!("true"))?;
    toast.AppendChild(&audio)?;

    let toast = ToastNotification::CreateToastNotification(&doc)?;
    toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, _| {
        if let Some(f) = ON_CLICK.get() {
            f(target.clone());
        }
        Ok(())
    }))?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(ID))?.Show(&toast)?;
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    shown.push_back(toast);
    if shown.len() > KEPT {
        shown.pop_front();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Shows one on the screen: run by hand.
    #[test]
    #[ignore]
    fn shows_a_toast() {
        super::try_show(&"FolderFox".into(), &"Test".into(), "C:\\".into()).unwrap();
    }
}
