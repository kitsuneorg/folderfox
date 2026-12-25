//! PE files (exe, dll, sys, ...): architecture, subsystem, version strings,
//! .NET and signature presence. Pure parsing, works on every platform.

use crate::i18n::{tr, trf};
use folderfox_preview_protocol::{PeMeta, PeSubsystem};
use std::collections::HashMap;
use std::path::Path;

use pelite::FileMap;
use pelite::PeFile;
use pelite::Wrap;
use pelite::image::{IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR, IMAGE_DIRECTORY_ENTRY_SECURITY};
use pelite::resources::version_info::Language;

use super::Info;

pub const EXTS: &[&str] = &["exe", "dll", "sys", "ocx", "cpl", "scr", "efi", "mui"];

fn machine(m: u16) -> String {
    match m {
        0x014c => "x86".into(),
        0x8664 => "x64".into(),
        0xAA64 => "ARM64".into(),
        0x01c0 | 0x01c4 => "ARM".into(),
        0x0200 => "Itanium".into(),
        0x0EBC => "EFI Byte Code".into(),
        0x5064 => "RISC-V 64".into(),
        other => format!("0x{other:04X}"),
    }
}

fn subsystem(s: u16) -> String {
    match s {
        0 => tr("не указана").into(),
        1 => tr("драйвер / нативная").into(),
        2 => tr("графическая (GUI)").into(),
        3 => tr("консоль").into(),
        5 => tr("OS/2 консоль").into(),
        7 => tr("POSIX консоль").into(),
        9 => "Windows CE".into(),
        10..=13 => "EFI".into(),
        14 => "Xbox".into(),
        16 => "Windows Boot".into(),
        other => format!("{other}"),
    }
}

fn subsystem_label(s: PeSubsystem) -> String {
    match s {
        PeSubsystem::Unspecified => tr("не указана").into(),
        PeSubsystem::NativeDriver => tr("драйвер / нативная").into(),
        PeSubsystem::Gui => tr("графическая (GUI)").into(),
        PeSubsystem::Console => tr("консоль").into(),
        PeSubsystem::Os2Console => tr("OS/2 консоль").into(),
        PeSubsystem::PosixConsole => tr("POSIX консоль").into(),
        PeSubsystem::WindowsCe => "Windows CE".into(),
        PeSubsystem::Efi => "EFI".into(),
        PeSubsystem::Xbox => "Xbox".into(),
        PeSubsystem::WindowsBoot => "Windows Boot".into(),
        PeSubsystem::Other(n) => format!("{n}"),
    }
}

fn info_from_meta(meta: PeMeta) -> Info {
    let mut out = Info::new();
    out.push((tr("Архитектура").into(), meta.arch));
    out.push((tr("Подсистема").into(), subsystem_label(meta.subsystem)));
    let version_fields = [
        (tr("Описание"), meta.description),
        (tr("Издатель"), meta.company),
        (tr("Продукт"), meta.product),
        (tr("Версия файла"), meta.file_version),
        (tr("Версия продукта"), meta.product_version),
        (tr("Авторские права"), meta.copyright),
        (tr("Исходное имя файла"), meta.original_name),
    ];
    for (label, value) in version_fields {
        if let Some(val) =
            value.map(|s| s.trim().trim_end_matches('\0').trim().to_string()).filter(|s| !s.is_empty())
        {
            out.push((label.into(), val));
        }
    }
    if meta.dotnet {
        out.push((".NET".into(), tr("да").into()));
    }
    out.push((tr("Подпись").into(), if meta.signed { tr("есть") } else { tr("нет") }.into()));
    out
}

/// Facts read through the format-specific `Pe` trait.
struct Facts {
    machine: u16,
    subsystem: u16,
    dotnet: bool,
    signed: bool,
    version: Option<HashMap<String, String>>,
}

macro_rules! facts {
    ($f:expr, $pe:ident, $subsystem:expr) => {{
        use pelite::$pe::Pe;
        let f = $f;
        let dd = f.data_directory();
        let has = |i: usize| dd.get(i).is_some_and(|d| d.VirtualAddress != 0 && d.Size != 0);
        let version = f.resources().ok().and_then(|r| r.version_info().ok()).and_then(|vi| {
            let info = vi.file_info();
            let lang: Option<Language> = info
                .langs
                .iter()
                .copied()
                .find(|l| info.strings.contains_key(l))
                .or_else(|| info.strings.keys().next().copied());
            lang.and_then(|l| info.strings.get(&l).cloned())
        });
        Facts {
            machine: f.file_header().Machine,
            subsystem: $subsystem(f.optional_header()),
            dotnet: has(IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR),
            signed: has(IMAGE_DIRECTORY_ENTRY_SECURITY),
            version,
        }
    }};
}

pub fn info(path: &Path) -> Result<Info, String> {
    match crate::preview_client::inspect_pe(path) {
        Ok(meta) => Ok(info_from_meta(meta)),
        Err(crate::preview_client::WorkerError::Unavailable) => info_in_process(path),
        Err(e) => Err(e.to_string()),
    }
}

fn info_in_process(path: &Path) -> Result<Info, String> {
    const MAX_PE_BYTES: u64 = 512 << 20;
    let meta = std::fs::metadata(path)
        .map_err(|e| trf("Не удалось открыть файл: {}", &[&crate::i18n::say(&e)]))?;
    if meta.len() > MAX_PE_BYTES {
        return Err(tr("Файл слишком большой для предпросмотра").to_string());
    }
    let map = FileMap::open(path).map_err(|e| trf("Не удалось открыть файл: {}", &[&crate::i18n::say(&e)]))?;
    let bytes: &[u8] = map.as_ref();
    let pe = PeFile::from_bytes(bytes).map_err(|_| tr("Это не исполняемый файл PE или он повреждён").to_string())?;
    let facts = match pe {
        Wrap::T32(f) => facts!(f, pe32, |o: &pelite::image::IMAGE_OPTIONAL_HEADER32| o.Subsystem),
        Wrap::T64(f) => facts!(f, pe64, |o: &pelite::image::IMAGE_OPTIONAL_HEADER64| o.Subsystem),
    };
    let mut out = Info::new();
    out.push((tr("Архитектура").into(), machine(facts.machine)));
    out.push((tr("Подсистема").into(), subsystem(facts.subsystem)));
    if let Some(v) = &facts.version {
        let labels = [
            ("FileDescription", tr("Описание")),
            ("CompanyName", tr("Издатель")),
            ("ProductName", tr("Продукт")),
            ("FileVersion", tr("Версия файла")),
            ("ProductVersion", tr("Версия продукта")),
            ("LegalCopyright", tr("Авторские права")),
            ("OriginalFilename", tr("Исходное имя файла")),
        ];
        for (key, label) in labels {
            if let Some(val) = v.get(key).map(|s| s.trim().trim_end_matches('\0').trim()).filter(|s| !s.is_empty()) {
                out.push((label.into(), val.to_string()));
            }
        }
    }
    if facts.dotnet {
        out.push((".NET".into(), tr("да").into()));
    }
    out.push((tr("Подпись").into(), if facts.signed { tr("есть") } else { tr("нет") }.into()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal PE32+ header: DOS stub, NT headers, no sections.
    fn tiny_pe(machine: u16, subsystem: u16) -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        b[0..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        let nt = 0x40;
        b[nt..nt + 4].copy_from_slice(b"PE\0\0");
        b[nt + 4..nt + 6].copy_from_slice(&machine.to_le_bytes());
        // NumberOfSections = 0; SizeOfOptionalHeader = 0xF0 (PE32+ with 16 dirs).
        b[nt + 20..nt + 22].copy_from_slice(&0xF0u16.to_le_bytes());
        let opt = nt + 24;
        b[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        // SizeOfHeaders, Subsystem at +68, NumberOfRvaAndSizes at +108.
        b[opt + 56..opt + 60].copy_from_slice(&0x1000u32.to_le_bytes());
        b[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes());
        b[opt + 68..opt + 70].copy_from_slice(&subsystem.to_le_bytes());
        b[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
        b
    }

    #[test]
    fn minimal_pe() {
        let dir = std::env::temp_dir().join(format!("folderfox-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.exe");
        std::fs::write(&p, tiny_pe(0x8664, 3)).unwrap();
        let info = info(&p).unwrap();
        assert!(info.contains(&("Архитектура".into(), "x64".into())));
        assert!(info.contains(&("Подсистема".into(), "консоль".into())));
        assert!(info.contains(&("Подпись".into(), "нет".into())));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_non_pe() {
        let dir = std::env::temp_dir().join(format!("folderfox-exe-n-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.dll");
        std::fs::write(&p, b"hello world, not a PE").unwrap();
        assert!(info(&p).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
