//! Which Kinora actions apply to an Explorer selection — the rules of the classic menu
//! (`kinora_explorer::layout::Context::actions`) for the Windows 11 menu. Pure logic, shared by
//! the shell extension DLL and `kinora-explorer` (included with `#[path]`; tested in both).

use crate::actions::Action;

/// Image extensions that get the image actions (same list as the classic menu).
pub const IMAGE_EXTS: [&str; 11] = ["png", "jpg", "jpeg", "jfif", "bmp", "gif", "webp", "tif", "tiff", "heic", "avif"];

/// Archive extensions that get the archive actions (same list as the classic menu and as
/// `kinora_archive::format::ARCHIVE_EXTS`).
pub const ARCHIVE_EXTS: [&str; 13] = ["zip", "7z", "rar", "tar", "gz", "tgz", "xz", "txz", "bz2", "tbz2", "tbz", "zst", "tzst"];

/// At most this many items are looked at to decide what shows (the menu must open fast); the
/// command still gets every selected item.
pub const SAMPLE: usize = 256;

/// What one selected item is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A file that is neither a PDF, an image nor an archive.
    File,
    /// A `.pdf` file.
    Pdf,
    /// An image file ([`IMAGE_EXTS`]).
    Image,
    /// An archive ([`ARCHIVE_EXTS`]).
    Archive,
    /// A folder.
    Folder,
    /// The empty space of a folder window (the folder itself is the item).
    Background,
    /// A drive root (`C:\`).
    Drive,
}

/// Every kind.
pub const KINDS: [Kind; 7] = [Kind::File, Kind::Pdf, Kind::Image, Kind::Archive, Kind::Folder, Kind::Background, Kind::Drive];

/// Order of the actions in the submenu (gives each kind the same order as the classic menu).
pub const MENU_ORDER: [Action; 16] = [
    Action::OpenPdf,
    Action::MergePdf,
    Action::Images,
    Action::Ocr,
    Action::OpenArchive,
    Action::ExtractHere,
    Action::ExtractTo,
    Action::CleanDev,
    Action::DiskMap,
    Action::Rename,
    Action::SendPhone,
    Action::AddZip,
    Action::Add7z,
    Action::Compress,
    Action::CopyPath,
    Action::OpenKinora,
];

impl Kind {
    /// Actions offered for this kind, in menu order (as the classic menu's contexts).
    pub fn actions(self) -> &'static [Action] {
        use Action::*;
        match self {
            Kind::File => &[Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora],
            Kind::Pdf => &[OpenPdf, MergePdf, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora],
            Kind::Image => &[Images, Ocr, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora],
            Kind::Archive => &[OpenArchive, ExtractHere, ExtractTo, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora],
            Kind::Folder => &[CleanDev, DiskMap, Rename, AddZip, Add7z, Compress, CopyPath, OpenKinora],
            Kind::Background => &[CleanDev, DiskMap, CopyPath, OpenKinora],
            Kind::Drive => &[DiskMap, CopyPath, OpenKinora],
        }
    }
}

/// Is `path` a drive root (`C:\`, `C:`)?
pub fn is_drive_root(path: &str) -> bool {
    let b = path.as_bytes();
    (b.len() == 3 && b[2] == b'\\' || b.len() == 2) && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Lower-case extension of the last path component (`None` without one).
pub fn extension(path: &str) -> Option<String> {
    let name = path.rsplit(['\\', '/']).next()?;
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

/// Kind of one item: `folder` = a real folder (not a zip "folder"), `background` = the item is
/// the folder whose empty space was right-clicked.
pub fn kind_of(path: &str, folder: bool, background: bool) -> Kind {
    if is_drive_root(path) {
        return Kind::Drive;
    }
    if background {
        return Kind::Background;
    }
    if folder {
        return Kind::Folder;
    }
    match extension(path).as_deref() {
        Some("pdf") => Kind::Pdf,
        Some(e) if IMAGE_EXTS.contains(&e) => Kind::Image,
        Some(e) if ARCHIVE_EXTS.contains(&e) => Kind::Archive,
        _ => Kind::File,
    }
}

/// A selection as the menu sees it: the kinds of (up to [`SAMPLE`]) items and the full count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// Distinct kinds of the sampled items.
    pub kinds: Vec<Kind>,
    /// Number of selected items (all of them, not only the sample).
    pub count: usize,
    /// An item without a file-system path was selected (Control Panel, a library, …).
    pub virtual_item: bool,
}

impl Selection {
    /// Build from (kind) of each sampled item.
    pub fn new(kinds: impl IntoIterator<Item = Kind>, count: usize) -> Selection {
        let mut s = Selection { count, ..Default::default() };
        for k in kinds {
            if !s.kinds.contains(&k) {
                s.kinds.push(k);
            }
        }
        s
    }
}

/// Does `a` apply to the selection (ignoring the user's on/off choice)?
pub fn applies(a: Action, sel: &Selection) -> bool {
    if sel.count == 0 || sel.kinds.is_empty() || sel.virtual_item {
        return false;
    }
    if !sel.kinds.iter().all(|k| k.actions().contains(&a)) {
        return false;
    }
    match a {
        // one image at a time; one root at a time; one archive in the browser
        Action::Ocr | Action::DiskMap | Action::CleanDev | Action::OpenArchive => sel.count == 1,
        // merging needs two files
        Action::MergePdf => sel.count >= 2,
        _ => true,
    }
}

/// The actions to show for `sel`, in menu order; `enabled` = the user's choice per action.
/// Empty when the "Kinora" item should be hidden altogether: like the classic menu, "Copy path"
/// and "Open Kinora" alone are not worth an item on files and folders (they are on drives and
/// folder backgrounds).
pub fn visible(sel: &Selection, enabled: &dyn Fn(Action) -> bool) -> Vec<Action> {
    let acts: Vec<Action> = MENU_ORDER.into_iter().filter(|a| enabled(*a) && applies(*a, sel)).collect();
    let only_generic = acts.iter().all(|a| matches!(a, Action::OpenKinora | Action::CopyPath));
    let roots_only = sel.kinds.iter().all(|k| matches!(k, Kind::Drive | Kind::Background));
    if only_generic && !roots_only {
        return Vec::new();
    }
    acts
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    fn sel(kinds: &[Kind], count: usize) -> Selection {
        Selection::new(kinds.iter().copied(), count)
    }

    #[test]
    fn kinds() {
        assert_eq!(kind_of(r"C:\a\B.PDF", false, false), Kind::Pdf);
        assert_eq!(kind_of(r"C:\a\ملف.JPEG", false, false), Kind::Image);
        assert_eq!(kind_of(r"C:\a\x.txt", false, false), Kind::File);
        assert_eq!(kind_of(r"C:\a\صور.ZIP", false, false), Kind::Archive);
        assert_eq!(kind_of(r"C:\a\src.tar.gz", false, false), Kind::Archive);
        assert_eq!(kind_of(r"C:\a\x.zip", true, false), Kind::Folder, "a folder named like an archive");
        assert_eq!(kind_of(r"C:\a\.pdf", false, false), Kind::File, "dot file, no extension");
        assert_eq!(kind_of(r"C:\a\noext", false, false), Kind::File);
        assert_eq!(kind_of(r"C:\a\photos.png", true, false), Kind::Folder, "a folder named like an image");
        assert_eq!(kind_of(r"C:\", true, false), Kind::Drive);
        assert_eq!(kind_of(r"D:\", true, true), Kind::Drive, "background of a drive root");
        assert_eq!(kind_of(r"C:\Users", true, true), Kind::Background);
        assert_eq!(kind_of(r"\\srv\share\", true, false), Kind::Folder);
    }

    #[test]
    fn single_items_match_the_classic_menu() {
        let all = |_| true;
        assert_eq!(visible(&sel(&[Kind::Pdf], 1), &all), vec![OpenPdf, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        assert_eq!(visible(&sel(&[Kind::Image], 1), &all), vec![Images, Ocr, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        assert_eq!(visible(&sel(&[Kind::File], 1), &all), vec![Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        assert_eq!(visible(&sel(&[Kind::Archive], 1), &all), vec![OpenArchive, ExtractHere, ExtractTo, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        assert_eq!(visible(&sel(&[Kind::Folder], 1), &all), vec![CleanDev, DiskMap, Rename, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        assert_eq!(visible(&sel(&[Kind::Background], 1), &all), vec![CleanDev, DiskMap, CopyPath, OpenKinora]);
        assert_eq!(visible(&sel(&[Kind::Drive], 1), &all), vec![DiskMap, CopyPath, OpenKinora]);
    }

    #[test]
    fn multi_select() {
        let all = |_| true;
        // two PDFs: merge appears, single-file actions stay
        assert_eq!(visible(&sel(&[Kind::Pdf], 2), &all), vec![OpenPdf, MergePdf, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        // two images: no OCR (one image at a time)
        assert_eq!(visible(&sel(&[Kind::Image], 2), &all), vec![Images, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        // PDF + image: only what both have
        assert_eq!(visible(&sel(&[Kind::Pdf, Kind::Image], 2), &all), vec![Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        // two archives: extract both, no browser (one archive at a time)
        assert_eq!(visible(&sel(&[Kind::Archive], 2), &all), vec![ExtractHere, ExtractTo, Rename, SendPhone, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        // folders: no disk map / clean (one root)
        assert_eq!(visible(&sel(&[Kind::Folder], 3), &all), vec![Rename, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        // file + folder: rename and the archive makers are common
        assert_eq!(visible(&sel(&[Kind::File, Kind::Folder], 2), &all), vec![Rename, AddZip, Add7z, Compress, CopyPath, OpenKinora]);
        // drive + folder: nothing real in common → hidden
        assert!(visible(&sel(&[Kind::Drive, Kind::Folder], 2), &all).is_empty());
        // two drives: copy path / open stay (useful on drives)
        assert_eq!(visible(&sel(&[Kind::Drive], 2), &all), vec![CopyPath, OpenKinora]);
    }

    #[test]
    fn user_choices_and_empty() {
        let no_rename_send = |a| !matches!(a, Rename | SendPhone | AddZip | Add7z | Compress);
        // a plain file keeps only the generic actions → no Kinora item
        assert!(visible(&sel(&[Kind::File], 1), &no_rename_send).is_empty());
        assert_eq!(visible(&sel(&[Kind::Pdf], 1), &no_rename_send), vec![OpenPdf, CopyPath, OpenKinora]);
        assert!(visible(&sel(&[Kind::Drive], 1), &|_| false).is_empty());
        assert!(visible(&Selection::default(), &|_| true).is_empty());
        let mut v = sel(&[Kind::File], 1);
        v.virtual_item = true;
        assert!(visible(&v, &|_| true).is_empty());
    }

    #[test]
    fn menu_order_covers_every_action_once() {
        let mut ids: Vec<_> = MENU_ORDER.iter().map(|a| a.id()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), crate::actions::ALL.len());
        // each kind's list is in menu order
        for k in KINDS {
            let pos: Vec<usize> = k.actions().iter().map(|a| MENU_ORDER.iter().position(|b| b == a).unwrap()).collect();
            assert!(pos.windows(2).all(|w| w[0] < w[1]), "{k:?}");
        }
    }
}
