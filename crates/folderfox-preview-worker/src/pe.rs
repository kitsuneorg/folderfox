//! Isolated PE (`.exe`/`.dll`) header and version-resource inspection
//! (`pelite`) inside `folderfox-preview-worker`.
//!
//! Returns structured fields; the host adds localized labels.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use folderfox_preview_protocol::{ErrorCode, PeMeta, PeSubsystem};
use pelite::image::{IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR, IMAGE_DIRECTORY_ENTRY_SECURITY};
use pelite::resources::version_info::Language;
use pelite::{FileMap, PeFile, Wrap};

/// Largest PE file accepted for preview.
const MAX_PE_BYTES: u64 = 512 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeError {
    pub code: ErrorCode,
    pub message: String,
}

impl PeError {
    fn corrupt(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::Corrupt, message: message.into() }
    }

    fn limit(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::LimitExceeded, message: message.into() }
    }
}

impl std::fmt::Display for PeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PeError {}

fn damaged() -> PeError {
    PeError::corrupt("файл повреждён или не поддерживается")
}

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

fn subsystem(s: u16) -> PeSubsystem {
    match s {
        0 => PeSubsystem::Unspecified,
        1 => PeSubsystem::NativeDriver,
        2 => PeSubsystem::Gui,
        3 => PeSubsystem::Console,
        5 => PeSubsystem::Os2Console,
        7 => PeSubsystem::PosixConsole,
        9 => PeSubsystem::WindowsCe,
        10..=13 => PeSubsystem::Efi,
        14 => PeSubsystem::Xbox,
        16 => PeSubsystem::WindowsBoot,
        other => PeSubsystem::Other(other),
    }
}

/// Facts read through the format-specific `Pe` trait.
struct Facts {
    machine: u16,
    subsystem: u16,
    dotnet: bool,
    signed: bool,
    version: Option<HashMap<String, String>>,
    exports_count: Option<usize>,
    imports_count: Option<usize>,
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
        let exports_count = f.exports().ok().map(|e| e.functions().map_or(0, |s| s.len()));
        let imports_count = f.imports().ok().map(|i| i.iter().count());
        Facts {
            machine: f.file_header().Machine,
            subsystem: $subsystem(f.optional_header()),
            dotnet: has(IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR),
            signed: has(IMAGE_DIRECTORY_ENTRY_SECURITY),
            version,
            exports_count,
            imports_count,
        }
    }};
}

fn version_field(
    version: &Option<HashMap<String, String>>,
    key: &str,
) -> Option<String> {
    let v = version.as_ref()?;
    v.get(key)
        .map(|s| s.trim().trim_end_matches('\0').trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn inspect(path: &Path) -> Result<PeMeta, PeError> {
    let result = catch_unwind(AssertUnwindSafe(|| inspect_inner(path)));
    result.unwrap_or_else(|_| Err(damaged()))
}

fn inspect_inner(path: &Path) -> Result<PeMeta, PeError> {
    let meta = std::fs::metadata(path).map_err(|e| PeError::corrupt(e.to_string()))?;
    if !meta.is_file() {
        return Err(damaged());
    }
    if meta.len() > MAX_PE_BYTES {
        return Err(PeError::limit("Файл слишком большой для предпросмотра"));
    }
    let map =
        FileMap::open(path).map_err(|e| PeError::corrupt(format!("Не удалось открыть файл: {e}")))?;
    let bytes: &[u8] = map.as_ref();
    let pe = PeFile::from_bytes(bytes)
        .map_err(|_| PeError::corrupt("Это не исполняемый файл PE или он повреждён"))?;
    let facts = match pe {
        Wrap::T32(f) => facts!(f, pe32, |o: &pelite::image::IMAGE_OPTIONAL_HEADER32| o.Subsystem),
        Wrap::T64(f) => facts!(f, pe64, |o: &pelite::image::IMAGE_OPTIONAL_HEADER64| o.Subsystem),
    };
    let version = facts.version;
    Ok(PeMeta {
        arch: machine(facts.machine),
        subsystem: subsystem(facts.subsystem),
        signed: facts.signed,
        dotnet: facts.dotnet,
        description: version_field(&version, "FileDescription"),
        company: version_field(&version, "CompanyName"),
        product: version_field(&version, "ProductName"),
        file_version: version_field(&version, "FileVersion"),
        product_version: version_field(&version, "ProductVersion"),
        copyright: version_field(&version, "LegalCopyright"),
        original_name: version_field(&version, "OriginalFilename"),
        exports_count: facts.exports_count,
        imports_count: facts.imports_count,
    })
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
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.exe");
        std::fs::write(&p, tiny_pe(0x8664, 3)).unwrap();
        let meta = inspect(&p).unwrap();
        assert_eq!(meta.arch, "x64");
        assert_eq!(meta.subsystem, PeSubsystem::Console);
        assert!(!meta.signed);
        assert!(!meta.dotnet);
    }

    #[test]
    fn corrupt_inputs_return_clean_errors() {
        let dir = tempfile::tempdir().unwrap();
        for (name, data) in [
            ("not-pe.dll", &b"hello world, not a PE"[..]),
            ("truncated.exe", &b"MZ"[..]),
            ("empty.sys", &b""[..]),
        ] {
            let p = dir.path().join(name);
            std::fs::write(&p, data).unwrap();
            let res = inspect(&p);
            assert!(res.is_err(), "{name} should fail cleanly");
            let err = res.unwrap_err();
            assert_eq!(err.code, ErrorCode::Corrupt, "{name}");
            assert!(!err.message.is_empty(), "{name}");
        }
        assert!(inspect(&dir.path().join("missing.exe")).is_err());
    }
}
