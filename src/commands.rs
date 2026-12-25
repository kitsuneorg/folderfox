//! Unified command availability rules shared by CommandBar, Menu, Palette, Keymap, and StatusBar.
//!
//! Every command in [`crate::keymap::actions`] is evaluated through [`availability`] using
//! a pure, zero-I/O [`CommandCtx`] snapshot so buttons, menus, the command palette, and
//! keyboard shortcuts never disagree about whether an action can run.

use crate::fs;
use crate::location::{Location, LocationCaps, can_receive_transfer};
use crate::settings::UiConfig;

/// Result of querying whether a command can execute in the current [`CommandCtx`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    /// Command is available and has an active handler for the current context.
    Enabled,
    /// Command is known, but cannot run right now; carries a short Russian UI reason
    /// (translated via `i18n::tr` at display time).
    Disabled(&'static str),
    /// Command should not be listed in UI surfaces (e.g. `OpenPalette` inside the palette itself).
    Hidden,
}

impl Availability {
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }

    pub const fn disabled_reason(self) -> Option<&'static str> {
        match self {
            Self::Disabled(r) => Some(r),
            Self::Enabled | Self::Hidden => None,
        }
    }

    pub const fn is_hidden(self) -> bool {
        matches!(self, Self::Hidden)
    }
}

/// Pure, zero-I/O snapshot of Workspace + active pane state used by [`availability`].
#[derive(Clone, Debug)]
pub struct CommandCtx {
    pub loc: Location,
    pub caps: LocationCaps,
    pub searching: bool,
    pub selection_count: usize,
    pub selected_local_file_count: usize,
    pub has_local_file: bool,
    pub has_other_pane: bool,
    pub other_loc: Option<Location>,
    pub other_caps: Option<LocationCaps>,
    pub other_has_local_file: bool,
    pub in_trash: bool,
    pub ui: UiConfig,
    pub downloads_offered: bool,
    pub split_count: usize,
}

impl CommandCtx {
    /// Helper for tests and headless verification.
    #[cfg(test)]
    pub fn for_location(loc: Location) -> Self {
        let caps = loc.caps();
        let in_trash = loc.is_trash();
        Self {
            loc,
            caps,
            searching: false,
            selection_count: 0,
            selected_local_file_count: 0,
            has_local_file: false,
            has_other_pane: false,
            other_loc: None,
            other_caps: None,
            other_has_local_file: false,
            in_trash,
            ui: UiConfig::all(),
            downloads_offered: true,
            split_count: 1,
        }
    }
}

const REASON_MODULE_OFF: &str = "Модуль отключён в настройках";
const REASON_LIST_ONLY: &str = "Только в списке файлов";
const REASON_NEED_SELECTION: &str = "Ничего не выделено";
const REASON_NEED_LOCAL_FOLDER: &str = "Только для обычных папок";
const REASON_NEED_DUAL: &str = "Нужны две панели";
const REASON_NEED_TWO_FILES: &str = "Выберите два файла";
const REASON_NO_PASTE: &str = "Сюда нельзя вставить файлы";
const REASON_NO_MKDIR: &str = "Здесь нельзя создать папку";
const REASON_NO_PARENT: &str = "Уже на верхнем уровне";
const REASON_OTHER_NO_TRANSFER: &str = "Вторая панель не принимает файлы";
const REASON_COMPARE_COMPAT: &str = "Сравнение работает только для папок";
const REASON_NO_TRASH_RENAME: &str = "В корзине нельзя переименовать";
const REASON_NO_TRASH_CLIPBOARD: &str = "В корзине используйте «Восстановить»";
const REASON_SINGLE_PANE: &str = "Открыта одна панель";
const REASON_HOME_NO_PIN: &str = "Стартовую страницу нельзя закрепить";
const REASON_NO_TERMINAL_DIR: &str = "Нет локальной папки для терминала";
const REASON_DOWNLOADS_OFF: &str = "Вкладка загрузок отключена";

fn require_rows(ctx: &CommandCtx) -> Result<(), &'static str> {
    if ctx.caps.has(LocationCaps::ROWS) {
        Ok(())
    } else {
        Err(REASON_LIST_ONLY)
    }
}

fn require_rows_and_selection(ctx: &CommandCtx) -> Result<(), &'static str> {
    require_rows(ctx)?;
    if ctx.selection_count > 0 {
        Ok(())
    } else {
        Err(REASON_NEED_SELECTION)
    }
}

fn require_local_dir(ctx: &CommandCtx) -> Result<(), &'static str> {
    if ctx.caps.has(LocationCaps::ON_DISK) && !ctx.searching {
        Ok(())
    } else {
        Err(REASON_NEED_LOCAL_FOLDER)
    }
}

/// Evaluates whether command `id` (from [`crate::keymap::actions`]) is enabled, disabled
/// (with a short user-facing reason), or hidden in `ctx`.
pub fn availability(id: &str, ctx: &CommandCtx) -> Availability {
    let check = |res: Result<(), &'static str>| match res {
        Ok(()) => Availability::Enabled,
        Err(reason) => Availability::Disabled(reason),
    };

    match id {
        // Never listed inside the command palette.
        "OpenPalette" => Availability::Hidden,

        // Feature-flagged tools & modules (shown greyed-out with reason in Palette).
        "OpenDiskUsage" => {
            if ctx.ui.feat_disk_usage {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_MODULE_OFF)
            }
        }
        "OpenDownloads" => {
            if ctx.downloads_offered {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_DOWNLOADS_OFF)
            }
        }
        "OpenShelf" => {
            if ctx.ui.feat_shelf {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_MODULE_OFF)
            }
        }
        "AddToShelf" => {
            if !ctx.ui.feat_shelf {
                return Availability::Disabled(REASON_MODULE_OFF);
            }
            check(require_rows_and_selection(ctx))
        }
        "OpenTagPicker" => {
            if !ctx.ui.feat_tags {
                return Availability::Disabled(REASON_MODULE_OFF);
            }
            check(require_local_dir(ctx).and_then(|_| require_rows_and_selection(ctx)))
        }
        "OpenOrganizer" => {
            if !ctx.ui.feat_organizer {
                return Availability::Disabled(REASON_MODULE_OFF);
            }
            check(require_local_dir(ctx))
        }
        "OpenGitPanel" => {
            if ctx.ui.feat_git {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_MODULE_OFF)
            }
        }
        "OpenRecycleBin" => {
            if ctx.ui.feat_recycle {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_MODULE_OFF)
            }
        }
        "OpenCloudManager" => {
            if ctx.ui.feat_clouds {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_MODULE_OFF)
            }
        }
        "OpenLocalSend" => {
            if ctx.ui.feat_localsend {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_MODULE_OFF)
            }
        }
        "OpenSpeedTest" => Availability::Hidden,
        "FindDuplicates" => {
            if !ctx.ui.feat_dupes {
                return Availability::Disabled(REASON_MODULE_OFF);
            }
            if ctx.caps.has(LocationCaps::WALK) && !ctx.searching {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_NEED_LOCAL_FOLDER)
            }
        }
        "OpenTerminal" => {
            if !ctx.ui.feat_terminal {
                return Availability::Disabled(REASON_MODULE_OFF);
            }
            if !matches!(ctx.loc, Location::Shell(_) | Location::Gvfs { .. } | Location::Cloud { .. }) {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_NO_TERMINAL_DIR)
            }
        }
        "QuickConvert" => {
            if !ctx.ui.feat_convert {
                return Availability::Disabled(REASON_MODULE_OFF);
            }
            check(require_local_dir(ctx).and_then(|_| require_rows_and_selection(ctx)))
        }
        "QuickLook" => {
            if !ctx.ui.feat_quicklook {
                return Availability::Disabled(REASON_MODULE_OFF);
            }
            check(require_rows_and_selection(ctx))
        }

        // File list navigation & selection (require ROWS).
        "Open" => check(require_rows_and_selection(ctx)),
        "SelectPrev"
        | "SelectNext"
        | "SelectFirst"
        | "SelectLast"
        | "SelectPageUp"
        | "SelectPageDown"
        | "ExtendPrev"
        | "ExtendNext"
        | "ExtendFirst"
        | "ExtendLast"
        | "ExtendPageUp"
        | "ExtendPageDown"
        | "SelectAll"
        | "InvertSelection"
        | "SelectSameExt"
        | "SelectLeft"
        | "SelectRight"
        | "ExtendLeft"
        | "ExtendRight"
        | "ToggleHidden"
        | "ToggleFreezeOrder"
        | "ContextMenu"
        | "TypePath" => check(require_rows(ctx)),

        "ClearSelection" => {
            if ctx.caps.has(LocationCaps::ROWS)
                || matches!(ctx.loc, Location::DiskUsage(_) | Location::Downloads)
            {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_LIST_ONLY)
            }
        }

        "GoUp" => {
            if ctx.searching || fs::parent_of(&ctx.loc.to_path()).is_some() {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_NO_PARENT)
            }
        }

        // Folder mutations.
        "NewFolder" => {
            if ctx.caps.has(LocationCaps::MKDIR) {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_NO_MKDIR)
            }
        }
        "PasteFiles" => {
            if ctx.caps.has(LocationCaps::PASTE) {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_NO_PASTE)
            }
        }

        // Selection-dependent file operations.
        "CopyFiles" | "CutFiles" => {
            if ctx.in_trash {
                return Availability::Disabled(REASON_NO_TRASH_CLIPBOARD);
            }
            check(require_rows_and_selection(ctx))
        }
        "CopyPath"
        | "CopyNames"
        | "OpenInNewTab"
        | "OpenInNewWindow" => check(require_rows_and_selection(ctx)),

        "OpenInOtherPane" => check(require_rows(ctx)),

        "ShowProperties" => {
            if ctx.caps.has(LocationCaps::ON_DISK) {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_NEED_LOCAL_FOLDER)
            }
        }

        "Rename" => {
            if ctx.in_trash {
                return Availability::Disabled(REASON_NO_TRASH_RENAME);
            }
            check(require_rows_and_selection(ctx))
        }
        "BatchRenameOpen" => {
            if ctx.in_trash {
                return Availability::Disabled(REASON_NO_TRASH_RENAME);
            }
            check(require_local_dir(ctx).and_then(|_| require_rows_and_selection(ctx)))
        }
        "CreateArchive" => {
            if ctx.in_trash {
                return Availability::Disabled(REASON_NEED_LOCAL_FOLDER);
            }
            check(require_rows_and_selection(ctx))
        }
        "DuplicateFiles"
        | "MoveToNewFolder"
        | "ExtractHere"
        | "ExtractToFolder"
        | "RotateImageCw"
        | "RotateImageCcw" => {
            check(require_local_dir(ctx).and_then(|_| require_rows_and_selection(ctx)))
        }

        "DeleteToTrash" | "DeletePermanently" => {
            if matches!(ctx.loc, Location::DiskUsage(_)) {
                Availability::Enabled
            } else {
                check(require_rows_and_selection(ctx))
            }
        }

        "CompareFiles" => {
            if !ctx.caps.has(LocationCaps::ROWS) {
                Availability::Disabled(REASON_LIST_ONLY)
            } else if ctx.selected_local_file_count == 2
                || (ctx.has_other_pane && ctx.has_local_file && ctx.other_has_local_file)
            {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_NEED_TWO_FILES)
            }
        }

        // Dual-pane and split commands.
        "MoveToOther" => {
            if !ctx.has_other_pane {
                return Availability::Disabled(REASON_NEED_DUAL);
            }
            if !ctx.caps.has(LocationCaps::ROWS) {
                return Availability::Disabled(REASON_LIST_ONLY);
            }
            if !ctx.other_loc.as_ref().is_some_and(can_receive_transfer) {
                return Availability::Disabled(REASON_OTHER_NO_TRANSFER);
            }
            if ctx.selection_count == 0 {
                return Availability::Disabled(REASON_NEED_SELECTION);
            }
            Availability::Enabled
        }
        "ComparePanes" => {
            if !ctx.has_other_pane {
                return Availability::Disabled(REASON_NEED_DUAL);
            }
            let ok = ctx.caps.has(LocationCaps::COMPARE_TARGET)
                && ctx.other_caps.is_some_and(|c| c.has(LocationCaps::COMPARE_TARGET));
            if ok {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_COMPARE_COMPAT)
            }
        }
        "SwapPanes" => {
            if ctx.has_other_pane {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_NEED_DUAL)
            }
        }
        "SyncOtherPane" => Availability::Enabled,
        "CloseSplitPane" => {
            if ctx.split_count > 1 {
                Availability::Enabled
            } else {
                Availability::Disabled(REASON_SINGLE_PANE)
            }
        }

        // Location-guarded window commands.
        "PinFolder" => {
            if ctx.loc.is_home() {
                Availability::Disabled(REASON_HOME_NO_PIN)
            } else {
                Availability::Enabled
            }
        }
        "OpenTimeMachine" => check(require_local_dir(ctx)),

        // Always-available window/navigation/workspace commands.
        "GoBack"
        | "GoForward"
        | "Refresh"
        | "CopyOrRefresh"
        | "FocusAddress"
        | "GoToClipboardPath"
        | "FocusNextRegion"
        | "FocusPrevRegion"
        | "Undo"
        | "Redo"
        | "ZoomIn"
        | "ZoomOut"
        | "ZoomReset"
        | "QuickJumpOpen"
        | "OpenSemanticSearch"
        | "ToggleFolderSizes"
        | "NewTab"
        | "NewWindow"
        | "CloseTab"
        | "ReopenTab"
        | "SearchTabs"
        | "PinTab"
        | "RenameTab"
        | "CloseDuplicateTabs"
        | "SplitHorizontal"
        | "SplitVertical"
        | "NextTab"
        | "PrevTab"
        | "MoveTabToNewWindow"
        | "ToggleDual"
        | "SwitchSide"
        | "FocusFilter"
        | "FocusSearch"
        | "TogglePreview"
        | "OpenSettings"
        | "ToggleFilters"
        | "ToggleFocusMode"
        | "ToggleRail"
        | "OpenQuickCompare"
        | "OpenCustomActions"
        | "OpenWorkspaces"
        | "ToggleHopMode"
        | "OpenPropChooser"
        | "ResetUiLayout"
        | "OpenSmartCollections"
        | "CreateTestData"
        | "OpenDesignGallery" => Availability::Enabled,

        _ => Availability::Enabled,
    }
}

/// Returns true if `id` is explicitly classified in [`availability`] (used by tests to
/// guarantee newly added keymap actions never bypass the unified availability table).
#[cfg(test)]
pub fn is_classified(id: &str) -> bool {
    matches!(
        id,
        "Open"
            | "GoUp"
            | "GoBack"
            | "GoForward"
            | "Refresh"
            | "FocusAddress"
            | "GoToClipboardPath"
            | "FocusNextRegion"
            | "FocusPrevRegion"
            | "TypePath"
            | "CopyOrRefresh"
            | "MoveToOther"
            | "CopyFiles"
            | "DuplicateFiles"
            | "OpenInNewWindow"
            | "OpenInNewTab"
            | "CopyPath"
            | "CopyNames"
            | "CutFiles"
            | "PasteFiles"
            | "Undo"
            | "Redo"
            | "Rename"
            | "BatchRenameOpen"
            | "NewFolder"
            | "MoveToNewFolder"
            | "FindDuplicates"
            | "CreateArchive"
            | "ExtractHere"
            | "ExtractToFolder"
            | "QuickConvert"
            | "ShowProperties"
            | "DeleteToTrash"
            | "DeletePermanently"
            | "ContextMenu"
            | "SelectPrev"
            | "SelectNext"
            | "SelectFirst"
            | "SelectLast"
            | "SelectPageUp"
            | "SelectPageDown"
            | "ExtendPrev"
            | "ExtendNext"
            | "ExtendFirst"
            | "ExtendLast"
            | "ExtendPageUp"
            | "ExtendPageDown"
            | "SelectAll"
            | "InvertSelection"
            | "SelectSameExt"
            | "SelectLeft"
            | "SelectRight"
            | "ExtendLeft"
            | "ExtendRight"
            | "ZoomIn"
            | "ZoomOut"
            | "ZoomReset"
            | "OpenPalette"
            | "QuickJumpOpen"
            | "OpenSemanticSearch"
            | "OpenTerminal"
            | "ToggleFolderSizes"
            | "ComparePanes"
            | "ClearSelection"
            | "NewTab"
            | "NewWindow"
            | "CloseTab"
            | "ReopenTab"
            | "SearchTabs"
            | "PinTab"
            | "RenameTab"
            | "CloseDuplicateTabs"
            | "SplitHorizontal"
            | "SplitVertical"
            | "CloseSplitPane"
            | "NextTab"
            | "PrevTab"
            | "MoveTabToNewWindow"
            | "ToggleDual"
            | "SwapPanes"
            | "SyncOtherPane"
            | "OpenInOtherPane"
            | "SwitchSide"
            | "FocusFilter"
            | "FocusSearch"
            | "TogglePreview"
            | "ToggleHidden"
            | "OpenSettings"
            | "PinFolder"
            | "ToggleFilters"
            | "ToggleFocusMode"
            | "ToggleRail"
            | "OpenQuickCompare"
            | "CompareFiles"
            | "OpenSmartCollections"
            | "OpenCustomActions"
            | "OpenTimeMachine"
            | "ToggleFreezeOrder"
            | "QuickLook"
            | "OpenDiskUsage"
            | "OpenDownloads"
            | "OpenShelf"
            | "OpenWorkspaces"
            | "ToggleHopMode"
            | "AddToShelf"
            | "OpenTagPicker"
            | "OpenOrganizer"
            | "OpenPropChooser"
            | "OpenGitPanel"
            | "OpenRecycleBin"
            | "OpenCloudManager"
            | "OpenLocalSend"
            | "OpenSpeedTest"
            | "RotateImageCw"
            | "RotateImageCcw"
            | "ResetUiLayout"
            | "CreateTestData"
            | "OpenDesignGallery"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn every_keymap_action_is_explicitly_classified() {
        for def in crate::keymap::actions() {
            assert!(
                is_classified(def.id),
                "keymap action `{}` is missing from commands::availability()",
                def.id
            );
        }
    }

    #[test]
    fn page_locations_disable_list_and_mutation_commands() {
        let dir = PathBuf::from("/tmp/repo");
        for loc in [
            Location::Home,
            Location::Git(Some(dir.clone())),
            Location::DiskUsage(Some(dir)),
            Location::Downloads,
        ] {
            let ctx = CommandCtx::for_location(loc.clone());
            assert!(!availability("NewFolder", &ctx).is_enabled(), "{loc:?} NewFolder");
            assert!(!availability("PasteFiles", &ctx).is_enabled(), "{loc:?} PasteFiles");
            assert!(!availability("CopyFiles", &ctx).is_enabled(), "{loc:?} CopyFiles");
            assert!(!availability("SelectNext", &ctx).is_enabled(), "{loc:?} SelectNext");
            // F5 and Refresh are always available across pages.
            assert!(availability("CopyOrRefresh", &ctx).is_enabled(), "{loc:?} CopyOrRefresh");
            assert!(availability("Refresh", &ctx).is_enabled(), "{loc:?} Refresh");
        }
    }

    #[test]
    fn dual_pane_git_disables_f6_and_compare() {
        let mut ctx = CommandCtx::for_location(Location::Local(PathBuf::from("/tmp/a")));
        ctx.selection_count = 1;
        ctx.has_other_pane = true;
        let git = Location::Git(Some(PathBuf::from("/tmp/repo")));
        ctx.other_caps = Some(git.caps());
        ctx.other_loc = Some(git);

        assert!(!availability("MoveToOther", &ctx).is_enabled());
        assert!(!availability("ComparePanes", &ctx).is_enabled());
        assert!(availability("CopyOrRefresh", &ctx).is_enabled());
    }

    #[test]
    fn disabled_module_returns_reason_instead_of_hiding() {
        let mut ctx = CommandCtx::for_location(Location::Local(PathBuf::from("/tmp")));
        ctx.ui.feat_git = false;
        assert_eq!(availability("OpenGitPanel", &ctx), Availability::Disabled(REASON_MODULE_OFF));
        assert_eq!(availability("OpenPalette", &ctx), Availability::Hidden);
    }
}
