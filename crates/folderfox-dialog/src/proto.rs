//! Named-pipe wire protocol between `folderfox_dialog.dll` (loaded inside any
//! Windows application) and `folderfox.exe --pick-pipe <pipe_name>`.
//!
//! Frame format: little-endian `u32` byte length + UTF-8 JSON payload.

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DialogMode {
    Open,
    Save,
    Folder,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogFilter {
    pub name: String,
    /// Semicolon-separated Windows spec, e.g. `"*.png;*.jpg"`.
    pub spec: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DialogRequest {
    pub mode: DialogMode,
    pub multi: bool,
    pub title: String,
    pub ok_label: String,
    pub folder: Option<String>,
    pub file_name: String,
    pub filters: Vec<DialogFilter>,
    /// 1-based filter index (matches `IFileDialog::SetFileTypeIndex`).
    pub filter_index: u32,
    pub default_ext: String,
    pub overwrite_prompt: bool,
    pub owner_hwnd: isize,
    pub app_exe: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DialogResponse {
    pub cancelled: bool,
    pub paths: Vec<String>,
    /// 1-based selected filter index.
    pub filter_index: u32,
}

const MAX_FRAME: usize = 4 * 1024 * 1024;

pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> std::io::Result<()> {
    let data = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
    let len = (data.len() as u32).to_le_bytes();
    w.write_all(&len)?;
    w.write_all(&data)?;
    w.flush()
}

pub fn read_frame<R: Read, T: serde::de::DeserializeOwned>(r: &mut R) -> std::io::Result<T> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "dialog frame too large",
        ));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    serde_json::from_slice(&buf).map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip() {
        let req = DialogRequest {
            mode: DialogMode::Save,
            multi: false,
            title: "Save As".into(),
            ok_label: "Save".into(),
            folder: Some("C:\\Users\\test".into()),
            file_name: "notes.txt".into(),
            filters: vec![DialogFilter { name: "Text".into(), spec: "*.txt".into() }],
            filter_index: 1,
            default_ext: "txt".into(),
            overwrite_prompt: true,
            owner_hwnd: 0,
            app_exe: "notepad.exe".into(),
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &req).unwrap();
        let back: DialogRequest = read_frame(&mut buf.as_slice()).unwrap();
        assert_eq!(back.mode, DialogMode::Save);
        assert_eq!(back.file_name, "notes.txt");
    }
}
