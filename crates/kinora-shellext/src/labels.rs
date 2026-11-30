//! Menu labels in English, Arabic and Turkish (the same text as `lang/*.explorer.txt`; a test
//! keeps them in step). Static, so opening the menu never reads language files.

use crate::actions::Action;
use crate::config::Lang;

/// Title of the top-level item.
pub const ROOT: &str = "Kinora";

/// Label of `a` in `lang`.
pub fn label(a: Action, lang: Lang) -> &'static str {
    use Action::*;
    match lang {
        Lang::En => a.label(),
        Lang::Ar => match a {
            OpenPdf => "فتح بقارئ PDF في Kinora",
            MergePdf => "دمج ملفات PDF",
            Images => "ضغط الصور أو تحويلها",
            Ocr => "نسخ النص من الصورة (OCR)",
            Rename => "إعادة التسمية بـ Kinora",
            SendPhone => "إرسال إلى الهاتف",
            CleanDev => "تنظيف مجلدات البناء هنا",
            DiskMap => "خريطة مساحة هذا المجلد",
            CopyPath => "نسخ المسار",
            OpenKinora => "فتح Kinora",
            OpenArchive => "فتح الأرشيف في Kinora",
            ExtractHere => "فك الضغط هنا",
            ExtractTo => "فك الضغط إلى مجلد باسمه",
            AddZip => "إضافة إلى أرشيف ZIP",
            Add7z => "إضافة إلى أرشيف 7z",
            Compress => "ضغط…",
        },
        Lang::Tr => match a {
            OpenPdf => "Kinora PDF okuyucuyla aç",
            MergePdf => "PDF'leri birleştir",
            Images => "Görselleri sıkıştır veya dönüştür",
            Ocr => "Görseldeki metni kopyala (OCR)",
            Rename => "Kinora ile yeniden adlandır",
            SendPhone => "Telefona gönder",
            CleanDev => "Buradaki derleme klasörlerini temizle",
            DiskMap => "Bu klasörün disk haritası",
            CopyPath => "Yolu kopyala",
            OpenKinora => "Kinora'yı aç",
            OpenArchive => "Arşivi Kinora'da aç",
            ExtractHere => "Buraya çıkart",
            ExtractTo => "Kendi klasörüne çıkart",
            AddZip => "ZIP arşivine ekle",
            Add7z => "7z arşivine ekle",
            Compress => "Sıkıştır…",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lang_file(name: &str) -> HashMap<String, String> {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lang").join(name);
        let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        text.trim_start_matches('\u{feff}')
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.split_once(" = "))
            .map(|(k, v)| (k.to_owned(), v.trim_end_matches('\r').to_owned()))
            .collect()
    }

    #[test]
    fn labels_match_the_language_files() {
        for (file, lang) in [("ar.explorer.txt", Lang::Ar), ("tr.explorer.txt", Lang::Tr)] {
            let m = lang_file(file);
            for a in crate::actions::ALL {
                assert_eq!(m.get(a.label()).map(String::as_str), Some(label(a, lang)), "{file}: {}", a.label());
            }
        }
        assert_eq!(label(Action::CopyPath, Lang::En), "Copy path");
    }
}
