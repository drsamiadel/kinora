//! The menu actions, where each one shows, and the hub tool id each one opens.

/// One entry of the "Kinora" submenu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Action {
    /// Open a PDF in Kinora's PDF reader (`pdf:<path>`, one per file).
    OpenPdf,
    /// Merge the selected PDFs (`pdfmerge:<paths>`).
    MergePdf,
    /// Compress / convert / resize images (`images:<paths>`).
    Images,
    /// Copy the text of an image (`ocr:<path>`, one per image).
    Ocr,
    /// Open an archive in the Archives tool (`archive-open:<path>`, one archive).
    OpenArchive,
    /// Extract archives into their own folder's directory (`archive-here:<paths>`).
    ExtractHere,
    /// Extract each archive into a new folder named after it (`archive-to:<paths>`).
    ExtractTo,
    /// Bulk renamer (`rename:<paths>`).
    Rename,
    /// Send files to the phone over the LAN (`send:<paths>`).
    SendPhone,
    /// Make `<name>.zip` of the selection next to it (`archive-zip:<paths>`).
    AddZip,
    /// Make `<name>.7z` of the selection next to it (`archive-7z:<paths>`).
    Add7z,
    /// Open the Archives tool's "Create archive" with the selection (`archive-new:<paths>`).
    Compress,
    /// Cleaner, Developer tab, rooted here (`clean-dev:<folder>`).
    CleanDev,
    /// Disk space map of this folder / drive (`diskmap:<path>`).
    DiskMap,
    /// Copy the full path(s) to the clipboard (done by the command line, Kinora is not opened).
    CopyPath,
    /// Open the hub.
    OpenKinora,
}

/// Every action in submenu order.
pub const ALL: [Action; 16] = [
    Action::OpenPdf,
    Action::MergePdf,
    Action::Images,
    Action::Ocr,
    Action::OpenArchive,
    Action::ExtractHere,
    Action::ExtractTo,
    Action::Rename,
    Action::SendPhone,
    Action::AddZip,
    Action::Add7z,
    Action::Compress,
    Action::CleanDev,
    Action::DiskMap,
    Action::CopyPath,
    Action::OpenKinora,
];

/// Separator between paths inside one tool id (`|` cannot appear in a Windows path).
pub const PATH_SEP: char = '|';

/// How many items one invocation takes (`MultiSelectModel`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Multi {
    /// Shown only for a single selected item.
    Single,
    /// Shown for up to 100 items (legacy command verbs); Explorer starts one process per item and
    /// the command line batches them back into one request.
    Player,
}

impl Multi {
    /// Registry value.
    pub fn as_str(self) -> &'static str {
        match self {
            Multi::Single => "Single",
            Multi::Player => "Player",
        }
    }
}

impl Action {
    /// Command-line token (`kinora.exe --explorer <id> …`) and settings key suffix
    /// (`explorer.action.<id>`).
    pub fn id(self) -> &'static str {
        match self {
            Action::OpenPdf => "pdf",
            Action::MergePdf => "pdfmerge",
            Action::Images => "images",
            Action::Ocr => "ocr",
            Action::OpenArchive => "archive-open",
            Action::ExtractHere => "archive-here",
            Action::ExtractTo => "archive-to",
            Action::Rename => "rename",
            Action::SendPhone => "send",
            Action::AddZip => "archive-zip",
            Action::Add7z => "archive-7z",
            Action::Compress => "archive-new",
            Action::CleanDev => "clean-dev",
            Action::DiskMap => "diskmap",
            Action::CopyPath => "copy-path",
            Action::OpenKinora => "open",
        }
    }

    /// Parse a command-line token.
    pub fn from_id(s: &str) -> Option<Action> {
        ALL.into_iter().find(|a| a.id().eq_ignore_ascii_case(s))
    }

    /// English menu label (translated with `tr` when the menu is written).
    pub fn label(self) -> &'static str {
        match self {
            Action::OpenPdf => "Open with Kinora PDF reader",
            Action::MergePdf => "Merge PDFs",
            Action::Images => "Compress or convert images",
            Action::Ocr => "Copy text from image (OCR)",
            Action::OpenArchive => "Open archive in Kinora",
            Action::ExtractHere => "Extract here",
            Action::ExtractTo => "Extract to its own folder",
            Action::Rename => "Rename with Kinora",
            Action::SendPhone => "Send to phone",
            Action::AddZip => "Add to ZIP archive",
            Action::Add7z => "Add to 7z archive",
            Action::Compress => "Compress…",
            Action::CleanDev => "Clean build folders here",
            Action::DiskMap => "Disk map of this folder",
            Action::CopyPath => "Copy path",
            Action::OpenKinora => "Open Kinora",
        }
    }

    /// English one-line description for the tool view / Settings.
    pub fn hint(self) -> &'static str {
        match self {
            Action::OpenPdf => "PDF files",
            Action::MergePdf => "Two or more PDF files",
            Action::Images => "Image files (PNG, JPEG, WebP, …)",
            Action::Ocr => "One image file; Arabic and English text",
            Action::OpenArchive => "ZIP, 7z, RAR, TAR and more: browse, preview, extract",
            Action::ExtractHere => "Archives; asks before replacing files",
            Action::ExtractTo => "Archives; into a new folder named after each archive",
            Action::Rename => "Files and folders, many at once",
            Action::SendPhone => "Files, over your local network",
            Action::AddZip => "Files and folders; makes <name>.zip next to them",
            Action::Add7z => "Files and folders; makes <name>.7z next to them",
            Action::Compress => "Files and folders; choose the format, level and password",
            Action::CleanDev => "Folders and folder background",
            Action::DiskMap => "Folders, folder background and drives",
            Action::CopyPath => "Everywhere; Kinora does not open",
            Action::OpenKinora => "Everywhere",
        }
    }

    /// Settings key that turns this action on (default on).
    pub fn key(self) -> String {
        format!("explorer.action.{}", self.id())
    }

    /// Selection model in the registry.
    pub fn multi(self) -> Multi {
        match self {
            Action::Ocr | Action::OpenArchive => Multi::Single,
            _ => Multi::Player,
        }
    }

    /// Is the tool behind this action already in Kinora? (`false` = the hub says "coming soon").
    pub fn available(self) -> bool {
        matches!(
            self,
            Action::OpenPdf
                | Action::Ocr
                | Action::SendPhone
                | Action::Rename
                | Action::Images
                | Action::MergePdf
                | Action::CleanDev
                | Action::DiskMap
                | Action::CopyPath
                | Action::OpenKinora
                | Action::OpenArchive
                | Action::ExtractHere
                | Action::ExtractTo
                | Action::AddZip
                | Action::Add7z
                | Action::Compress
        )
    }

    /// Hub tool ids to open for `paths` (one request per entry). Empty for [`Action::CopyPath`].
    pub fn tool_ids(self, paths: &[String]) -> Vec<String> {
        let joined = || paths.join(&PATH_SEP.to_string());
        match self {
            Action::CopyPath => vec![],
            Action::OpenKinora => vec!["hub".into()],
            _ if paths.is_empty() => vec!["hub".into()],
            // One window per file.
            Action::OpenPdf | Action::Ocr => paths.iter().map(|p| format!("{}:{p}", self.id())).collect(),
            // One root at a time (the archive browser shows one archive).
            Action::DiskMap | Action::CleanDev | Action::OpenArchive => vec![format!("{}:{}", self.id(), paths[0])],
            Action::MergePdf | Action::Images | Action::Rename | Action::SendPhone | Action::ExtractHere | Action::ExtractTo | Action::AddZip | Action::Add7z | Action::Compress => {
                vec![format!("{}:{}", self.id(), joined())]
            }
        }
    }
}

/// Split a tool id produced by [`Action::tool_ids`] into (prefix, paths).
pub fn split_tool_id(id: &str) -> Option<(&str, Vec<String>)> {
    let (prefix, rest) = id.split_once(':')?;
    // "C:" would split a bare path; prefixes are at least 2 letters and never a drive letter.
    if prefix.len() < 2 {
        return None;
    }
    let paths = rest.split(PATH_SEP).map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned).collect();
    Some((prefix, paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_roundtrip_and_unique() {
        for a in ALL {
            assert_eq!(Action::from_id(a.id()), Some(a));
        }
        let mut ids: Vec<_> = ALL.iter().map(|a| a.id()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), ALL.len());
        assert_eq!(Action::from_id("nope"), None);
    }

    #[test]
    fn tool_ids() {
        let p = vec![r"C:\a b\ملف.pdf".to_string(), r"D:\x.pdf".to_string()];
        assert_eq!(Action::OpenPdf.tool_ids(&p), vec![r"pdf:C:\a b\ملف.pdf".to_string(), r"pdf:D:\x.pdf".to_string()]);
        assert_eq!(Action::MergePdf.tool_ids(&p), vec![r"pdfmerge:C:\a b\ملف.pdf|D:\x.pdf".to_string()]);
        assert_eq!(Action::DiskMap.tool_ids(&p), vec![r"diskmap:C:\a b\ملف.pdf".to_string()]);
        assert_eq!(Action::OpenKinora.tool_ids(&p), vec!["hub".to_string()]);
        assert!(Action::CopyPath.tool_ids(&p).is_empty());
        let ids = Action::Rename.tool_ids(&p);
        let (pre, paths) = split_tool_id(&ids[0]).unwrap();
        assert_eq!(pre, "rename");
        assert_eq!(paths, p);
        assert!(split_tool_id(r"C:\x").is_none());
        assert_eq!(Action::ExtractHere.tool_ids(&p), vec![r"archive-here:C:\a b\ملف.pdf|D:\x.pdf".to_string()]);
        assert_eq!(Action::OpenArchive.tool_ids(&p), vec![r"archive-open:C:\a b\ملف.pdf".to_string()]);
        let ids = Action::AddZip.tool_ids(&p);
        let (pre, paths) = split_tool_id(&ids[0]).unwrap();
        assert_eq!((pre, paths.len()), ("archive-zip", 2));
    }
}
