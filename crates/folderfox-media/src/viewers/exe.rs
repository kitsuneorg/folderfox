//! Executable and shared-library headers: PE (`exe`, `dll`, `sys`, ...),
//! ELF (`elf`, `so`, ...), and Mach-O / Universal fat binaries (`dylib`, ...).
//! Pure parsing, works on every platform.

use crate::i18n::{tr, trf};
use folderfox_preview_protocol::{PeMeta, PeSubsystem};
use std::collections::HashMap;
use std::io::Read as _;
use std::path::Path;

use pelite::FileMap;
use pelite::PeFile;
use pelite::Wrap;
use pelite::image::{IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR, IMAGE_DIRECTORY_ENTRY_SECURITY};
use pelite::resources::version_info::Language;

use super::Info;

pub const EXTS: &[&str] = &["exe", "dll", "sys", "ocx", "cpl", "scr", "efi", "mui", "so", "dylib", "elf"];

/// Maximum header bytes read locally when sniffing ELF or Mach-O headers.
const HEADER_BYTES: usize = 4096;

/// Maximum fat slices parsed from a Mach-O universal header (also separates
/// `0xCAFEBABE` Mach-O fat headers from Java `.class` files, whose bytes 4..8
/// hold minor/major classfile versions).
const MAX_FAT_ARCHES: usize = 32;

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

fn read_u16(bytes: &[u8], offset: usize, little_endian: bool) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    let pair = [slice[0], slice[1]];
    Some(if little_endian { u16::from_le_bytes(pair) } else { u16::from_be_bytes(pair) })
}

fn read_u32(bytes: &[u8], offset: usize, little_endian: bool) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    let quad = [slice[0], slice[1], slice[2], slice[3]];
    Some(if little_endian { u32::from_le_bytes(quad) } else { u32::from_be_bytes(quad) })
}

fn read_header(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; max_bytes];
    let mut len = 0;
    while len < buf.len() {
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(_) => return None,
        }
    }
    buf.truncate(len);
    Some(buf)
}

fn elf_machine(m: u16) -> String {
    match m {
        0x03 => "x86".into(),
        0x08 => "MIPS".into(),
        0x14 => "PowerPC".into(),
        0x15 => "PowerPC64".into(),
        0x28 => "arm".into(),
        0x3E => "x86_64".into(),
        0xB7 => "aarch64".into(),
        0xF3 => "riscv".into(),
        0x102 => "loongarch".into(),
        other => format!("0x{other:04X}"),
    }
}

fn elf_type(t: u16) -> String {
    match t {
        0 => tr("не указан").into(),
        1 => tr("Объектный файл").into(),
        2 => tr("Исполняемый файл").into(),
        3 => tr("Разделяемая библиотека").into(),
        4 => tr("Дамп памяти (core)").into(),
        other => format!("0x{other:04X}"),
    }
}

fn inspect_elf(bytes: &[u8]) -> Option<Info> {
    if bytes.get(0..4)? != b"\x7fELF" {
        return None;
    }
    let class = *bytes.get(4)?;
    let data = *bytes.get(5)?;
    let bits = match class {
        1 => "32-bit",
        2 => "64-bit",
        _ => return None,
    };
    let (little_endian, endian) = match data {
        1 => (true, "little-endian"),
        2 => (false, "big-endian"),
        _ => return None,
    };
    let e_type = read_u16(bytes, 16, little_endian)?;
    let e_machine = read_u16(bytes, 18, little_endian)?;

    let mut out = Info::new();
    out.push((tr("Формат").into(), "ELF".into()));
    out.push((tr("Разрядность").into(), bits.into()));
    out.push((tr("Порядок байт").into(), endian.into()));
    out.push((tr("Тип").into(), elf_type(e_type)));
    out.push((tr("Архитектура").into(), elf_machine(e_machine)));
    Some(out)
}

fn macho_cpu(cputype: u32) -> String {
    match cputype {
        7 => "x86".into(),
        0x0100_0007 => "x86_64".into(),
        12 => "arm".into(),
        0x0100_000C => "aarch64".into(),
        0x0200_000C => "arm64_32".into(),
        18 => "PowerPC".into(),
        0x0100_0012 => "PowerPC64".into(),
        other => format!("0x{other:08X}"),
    }
}

fn macho_type(filetype: u32) -> String {
    match filetype {
        1 => tr("Объектный файл").into(),
        2 => tr("Исполняемый файл").into(),
        4 => tr("Дамп памяти (core)").into(),
        6 => tr("Разделяемая библиотека").into(),
        7 => tr("Динамический загрузчик").into(),
        8 => tr("Пакет (bundle)").into(),
        10 => "dSYM".into(),
        11 => tr("Расширение ядра (kext)").into(),
        other => format!("0x{other:X}"),
    }
}

fn inspect_macho(bytes: &[u8]) -> Option<Info> {
    let magic = read_u32(bytes, 0, false)?;
    match magic {
        0xFEEDFACE | 0xCEFAEDFE | 0xFEEDFACF | 0xCFFAEDFE => {
            let (bits, little_endian) = match magic {
                0xFEEDFACE => ("32-bit", false),
                0xCEFAEDFE => ("32-bit", true),
                0xFEEDFACF => ("64-bit", false),
                0xCFFAEDFE => ("64-bit", true),
                _ => return None,
            };
            let endian = if little_endian { "little-endian" } else { "big-endian" };
            let cputype = read_u32(bytes, 4, little_endian)?;
            let filetype = read_u32(bytes, 12, little_endian)?;

            let mut out = Info::new();
            out.push((tr("Формат").into(), "Mach-O".into()));
            out.push((tr("Разрядность").into(), bits.into()));
            out.push((tr("Порядок байт").into(), endian.into()));
            out.push((tr("Тип").into(), macho_type(filetype)));
            out.push((tr("Архитектура").into(), macho_cpu(cputype)));
            Some(out)
        }
        0xCAFEBABE | 0xBEBAFECA => {
            let little_endian = magic == 0xBEBAFECA;
            let endian = if little_endian { "little-endian" } else { "big-endian" };
            let nfat_arch = read_u32(bytes, 4, little_endian)? as usize;
            if nfat_arch == 0 || nfat_arch > MAX_FAT_ARCHES {
                return None;
            }
            let table_end = 8usize.checked_add(nfat_arch.checked_mul(20)?)?;
            if bytes.len() < table_end {
                return None;
            }
            let mut arches = Vec::with_capacity(nfat_arch);
            for i in 0..nfat_arch {
                let entry_offset = 8usize.checked_add(i.checked_mul(20)?)?;
                let cputype = read_u32(bytes, entry_offset, little_endian)?;
                let name = macho_cpu(cputype);
                if !arches.contains(&name) {
                    arches.push(name);
                }
            }
            let mut out = Info::new();
            out.push((tr("Формат").into(), "Mach-O (Universal)".into()));
            out.push((tr("Порядок байт").into(), endian.into()));
            out.push((tr("Тип").into(), tr("Универсальный бинарный файл").into()));
            out.push((tr("Архитектура").into(), arches.join(", ")));
            Some(out)
        }
        _ => None,
    }
}

/// Parses ELF or Mach-O (thin or universal fat) metadata from raw header bytes.
pub fn inspect_header(bytes: &[u8]) -> Option<Info> {
    inspect_elf(bytes).or_else(|| inspect_macho(bytes))
}

pub fn info(path: &Path) -> Result<Info, String> {
    if let Some(header) = read_header(path, HEADER_BYTES)
        && let Some(parsed) = inspect_header(&header)
    {
        return Ok(parsed);
    }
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

    fn tiny_elf64_x86_64_exec() -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(b"\x7fELF");
        b[4] = 2; // ELFCLASS64
        b[5] = 1; // ELFDATA2LSB
        b[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        b[18..20].copy_from_slice(&0x3Eu16.to_le_bytes()); // EM_X86_64
        b
    }

    fn tiny_macho64_arm64_dylib() -> Vec<u8> {
        let mut b = vec![0u8; 32];
        b[0..4].copy_from_slice(&0xCFFAEDFEu32.to_be_bytes()); // MH_MAGIC_64 (LE bytes on disk)
        b[4..8].copy_from_slice(&0x0100_000Cu32.to_le_bytes()); // CPU_TYPE_ARM64
        b[12..16].copy_from_slice(&6u32.to_le_bytes()); // MH_DYLIB
        b
    }

    fn tiny_macho_fat_universal() -> Vec<u8> {
        let mut b = vec![0u8; 8 + 2 * 20];
        b[0..4].copy_from_slice(&0xCAFEBABEu32.to_be_bytes()); // FAT_MAGIC (BE)
        b[4..8].copy_from_slice(&2u32.to_be_bytes()); // nfat_arch = 2
        b[8..12].copy_from_slice(&0x0100_0007u32.to_be_bytes()); // x86_64
        b[28..32].copy_from_slice(&0x0100_000Cu32.to_be_bytes()); // arm64
        b
    }

    #[test]
    fn elf64_x86_64_header() {
        let dir = std::env::temp_dir().join(format!("folderfox-elf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("app.elf");
        std::fs::write(&p, tiny_elf64_x86_64_exec()).unwrap();
        let parsed = info(&p).unwrap();
        assert!(parsed.contains(&("Формат".into(), "ELF".into())));
        assert!(parsed.contains(&("Разрядность".into(), "64-bit".into())));
        assert!(parsed.contains(&("Порядок байт".into(), "little-endian".into())));
        assert!(parsed.contains(&("Тип".into(), "Исполняемый файл".into())));
        assert!(parsed.contains(&("Архитектура".into(), "x86_64".into())));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn macho64_arm64_header() {
        let dir = std::env::temp_dir().join(format!("folderfox-macho-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("lib.dylib");
        std::fs::write(&p, tiny_macho64_arm64_dylib()).unwrap();
        let parsed = info(&p).unwrap();
        assert!(parsed.contains(&("Формат".into(), "Mach-O".into())));
        assert!(parsed.contains(&("Разрядность".into(), "64-bit".into())));
        assert!(parsed.contains(&("Порядок байт".into(), "little-endian".into())));
        assert!(parsed.contains(&("Тип".into(), "Разделяемая библиотека".into())));
        assert!(parsed.contains(&("Архитектура".into(), "aarch64".into())));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn macho_universal_fat_header() {
        let dir = std::env::temp_dir().join(format!("folderfox-fat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("universal.dylib");
        std::fs::write(&p, tiny_macho_fat_universal()).unwrap();
        let parsed = info(&p).unwrap();
        assert!(parsed.contains(&("Формат".into(), "Mach-O (Universal)".into())));
        assert!(parsed.contains(&("Порядок байт".into(), "big-endian".into())));
        assert!(parsed.contains(&("Тип".into(), "Универсальный бинарный файл".into())));
        assert!(parsed.contains(&("Архитектура".into(), "x86_64, aarch64".into())));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn truncated_and_garbage_headers_do_not_panic() {
        assert!(inspect_header(b"").is_none());
        assert!(inspect_header(b"\x7fELF").is_none());
        assert!(inspect_header(b"\x7fELF\x02\x01").is_none());
        assert!(inspect_header(&[0xCF, 0xFA, 0xED, 0xFE, 0x0C]).is_none());
        assert!(inspect_header(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 2]).is_none());
        // Java class file magic (0xCAFEBABE, minor=0, major=65) must not match Fat Mach-O.
        assert!(inspect_header(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 65]).is_none());
        assert!(inspect_header(b"random garbage bytes").is_none());
    }
}
