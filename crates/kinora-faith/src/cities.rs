//! Bundled city list for offline location search: every Egyptian governorate capital plus
//! major cities of the Muslim world and of countries with large Muslim communities.
//! Coordinates are city centres; `tz` is the Windows time-zone key (DST-correct offsets come
//! from Windows, see [`crate::tz`]).

/// One city.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct City {
    /// Stable id (`faith.city`).
    pub id: &'static str,
    /// English name.
    pub en: &'static str,
    /// Arabic name.
    pub ar: &'static str,
    /// Turkish name when it differs from the English one (else "").
    pub tr: &'static str,
    /// ISO 3166 country code.
    pub cc: &'static str,
    /// Latitude (°N).
    pub lat: f64,
    /// Longitude (°E).
    pub lon: f64,
    /// Windows time-zone key name.
    pub tz: &'static str,
}

macro_rules! cities {
    ($( ($id:literal, $en:literal, $ar:literal, $tr:literal, $cc:literal, $lat:expr, $lon:expr, $tz:literal) ),* $(,)?) => {
        /// Every bundled city.
        pub const CITIES: &[City] = &[ $( City { id: $id, en: $en, ar: $ar, tr: $tr, cc: $cc, lat: $lat, lon: $lon, tz: $tz } ),* ];
    };
}

const EG: &str = "Egypt Standard Time";

cities![
    // ---- Egypt: the 27 governorate capitals (+ a few large cities) ----
    ("eg-cairo", "Cairo", "القاهرة", "Kahire", "EG", 30.0444, 31.2357, "Egypt Standard Time"),
    ("eg-giza", "Giza", "الجيزة", "Gize", "EG", 30.0131, 31.2089, "Egypt Standard Time"),
    ("eg-alexandria", "Alexandria", "الإسكندرية", "İskenderiye", "EG", 31.2001, 29.9187, "Egypt Standard Time"),
    ("eg-banha", "Banha (Qalyubia)", "بنها (القليوبية)", "", "EG", 30.4660, 31.1848, "Egypt Standard Time"),
    ("eg-zagazig", "Zagazig (Sharqia)", "الزقازيق (الشرقية)", "", "EG", 30.5877, 31.5020, "Egypt Standard Time"),
    ("eg-mansoura", "Mansoura (Dakahlia)", "المنصورة (الدقهلية)", "", "EG", 31.0409, 31.3785, "Egypt Standard Time"),
    ("eg-tanta", "Tanta (Gharbia)", "طنطا (الغربية)", "", "EG", 30.7865, 31.0004, "Egypt Standard Time"),
    ("eg-shibin", "Shibin El Kom (Monufia)", "شبين الكوم (المنوفية)", "", "EG", 30.5525, 31.0091, "Egypt Standard Time"),
    ("eg-kafrelsheikh", "Kafr El Sheikh", "كفر الشيخ", "", "EG", 31.1107, 30.9388, "Egypt Standard Time"),
    ("eg-damanhur", "Damanhur (Beheira)", "دمنهور (البحيرة)", "", "EG", 31.0341, 30.4682, "Egypt Standard Time"),
    ("eg-damietta", "Damietta", "دمياط", "Dimyat", "EG", 31.4165, 31.8133, "Egypt Standard Time"),
    ("eg-portsaid", "Port Said", "بورسعيد", "", "EG", 31.2653, 32.3019, "Egypt Standard Time"),
    ("eg-ismailia", "Ismailia", "الإسماعيلية", "", "EG", 30.5965, 32.2715, "Egypt Standard Time"),
    ("eg-suez", "Suez", "السويس", "Süveyş", "EG", 29.9668, 32.5498, "Egypt Standard Time"),
    ("eg-arish", "Arish (North Sinai)", "العريش (شمال سيناء)", "", "EG", 31.1316, 33.7984, "Egypt Standard Time"),
    ("eg-tor", "El Tor (South Sinai)", "الطور (جنوب سيناء)", "", "EG", 28.2364, 33.6225, "Egypt Standard Time"),
    ("eg-hurghada", "Hurghada (Red Sea)", "الغردقة (البحر الأحمر)", "", "EG", 27.2579, 33.8116, "Egypt Standard Time"),
    ("eg-faiyum", "Faiyum", "الفيوم", "", "EG", 29.3084, 30.8428, "Egypt Standard Time"),
    ("eg-benisuef", "Beni Suef", "بني سويف", "", "EG", 29.0661, 31.0994, "Egypt Standard Time"),
    ("eg-minya", "Minya", "المنيا", "", "EG", 28.1099, 30.7503, "Egypt Standard Time"),
    ("eg-asyut", "Asyut", "أسيوط", "", "EG", 27.1809, 31.1837, "Egypt Standard Time"),
    ("eg-sohag", "Sohag", "سوهاج", "", "EG", 26.5591, 31.6957, "Egypt Standard Time"),
    ("eg-qena", "Qena", "قنا", "", "EG", 26.1551, 32.7160, "Egypt Standard Time"),
    ("eg-luxor", "Luxor", "الأقصر", "Luksor", "EG", 25.6872, 32.6396, "Egypt Standard Time"),
    ("eg-aswan", "Aswan", "أسوان", "Asvan", "EG", 24.0889, 32.8998, "Egypt Standard Time"),
    ("eg-kharga", "Kharga (New Valley)", "الخارجة (الوادي الجديد)", "", "EG", 25.4390, 30.5586, "Egypt Standard Time"),
    ("eg-matruh", "Marsa Matruh", "مرسى مطروح", "", "EG", 31.3543, 27.2373, "Egypt Standard Time"),
    ("eg-sharm", "Sharm El Sheikh", "شرم الشيخ", "", "EG", 27.9158, 34.3300, "Egypt Standard Time"),
    ("eg-october", "6th of October City", "مدينة السادس من أكتوبر", "", "EG", 29.9285, 30.9188, "Egypt Standard Time"),
    ("eg-mahalla", "El Mahalla El Kubra", "المحلة الكبرى", "", "EG", 30.9697, 31.1636, "Egypt Standard Time"),
    // ---- Saudi Arabia & the Gulf ----
    ("sa-mecca", "Mecca", "مكة المكرمة", "Mekke", "SA", 21.4225, 39.8262, "Arab Standard Time"),
    ("sa-medina", "Medina", "المدينة المنورة", "Medine", "SA", 24.4672, 39.6111, "Arab Standard Time"),
    ("sa-riyadh", "Riyadh", "الرياض", "Riyad", "SA", 24.7136, 46.6753, "Arab Standard Time"),
    ("sa-jeddah", "Jeddah", "جدة", "Cidde", "SA", 21.4858, 39.1925, "Arab Standard Time"),
    ("sa-dammam", "Dammam", "الدمام", "", "SA", 26.4207, 50.0888, "Arab Standard Time"),
    ("sa-taif", "Taif", "الطائف", "", "SA", 21.2703, 40.4158, "Arab Standard Time"),
    ("sa-tabuk", "Tabuk", "تبوك", "Tebük", "SA", 28.3835, 36.5662, "Arab Standard Time"),
    ("sa-abha", "Abha", "أبها", "", "SA", 18.2164, 42.5053, "Arab Standard Time"),
    ("ae-dubai", "Dubai", "دبي", "Dubai", "AE", 25.2048, 55.2708, "Arabian Standard Time"),
    ("ae-abudhabi", "Abu Dhabi", "أبوظبي", "", "AE", 24.4539, 54.3773, "Arabian Standard Time"),
    ("ae-sharjah", "Sharjah", "الشارقة", "Şarika", "AE", 25.3463, 55.4209, "Arabian Standard Time"),
    ("kw-kuwait", "Kuwait City", "مدينة الكويت", "Kuveyt", "KW", 29.3759, 47.9774, "Arab Standard Time"),
    ("qa-doha", "Doha", "الدوحة", "Doha", "QA", 25.2854, 51.5310, "Arab Standard Time"),
    ("bh-manama", "Manama", "المنامة", "", "BH", 26.2285, 50.5860, "Arab Standard Time"),
    ("om-muscat", "Muscat", "مسقط", "Maskat", "OM", 23.5880, 58.3829, "Arabian Standard Time"),
    ("ye-sanaa", "Sanaa", "صنعاء", "San'a", "YE", 15.3694, 44.1910, "Arab Standard Time"),
    ("ye-aden", "Aden", "عدن", "Aden", "YE", 12.7855, 45.0187, "Arab Standard Time"),
    // ---- Levant & Iraq ----
    ("ps-jerusalem", "Jerusalem (Al-Quds)", "القدس", "Kudüs", "PS", 31.7767, 35.2345, "West Bank Standard Time"),
    ("ps-gaza", "Gaza", "غزة", "Gazze", "PS", 31.5017, 34.4668, "West Bank Standard Time"),
    ("jo-amman", "Amman", "عمّان", "Amman", "JO", 31.9454, 35.9284, "Jordan Standard Time"),
    ("sy-damascus", "Damascus", "دمشق", "Şam", "SY", 33.5138, 36.2765, "Syria Standard Time"),
    ("sy-aleppo", "Aleppo", "حلب", "Halep", "SY", 36.2021, 37.1343, "Syria Standard Time"),
    ("lb-beirut", "Beirut", "بيروت", "Beyrut", "LB", 33.8938, 35.5018, "Middle East Standard Time"),
    ("iq-baghdad", "Baghdad", "بغداد", "Bağdat", "IQ", 33.3152, 44.3661, "Arabic Standard Time"),
    ("iq-basra", "Basra", "البصرة", "Basra", "IQ", 30.5085, 47.7804, "Arabic Standard Time"),
    ("iq-erbil", "Erbil", "أربيل", "Erbil", "IQ", 36.1901, 44.0091, "Arabic Standard Time"),
    // ---- North Africa ----
    ("ly-tripoli", "Tripoli", "طرابلس", "Trablus", "LY", 32.8872, 13.1913, "Libya Standard Time"),
    ("ly-benghazi", "Benghazi", "بنغازي", "Bingazi", "LY", 32.1194, 20.0868, "Libya Standard Time"),
    ("tn-tunis", "Tunis", "تونس", "Tunus", "TN", 36.8065, 10.1815, "W. Central Africa Standard Time"),
    ("dz-algiers", "Algiers", "الجزائر", "Cezayir", "DZ", 36.7538, 3.0588, "W. Central Africa Standard Time"),
    ("ma-rabat", "Rabat", "الرباط", "Rabat", "MA", 34.0209, -6.8416, "Morocco Standard Time"),
    ("ma-casablanca", "Casablanca", "الدار البيضاء", "Kazablanka", "MA", 33.5731, -7.5898, "Morocco Standard Time"),
    ("mr-nouakchott", "Nouakchott", "نواكشوط", "Nouakchott", "MR", 18.0735, -15.9582, "Greenwich Standard Time"),
    ("sd-khartoum", "Khartoum", "الخرطوم", "Hartum", "SD", 15.5007, 32.5599, "Sudan Standard Time"),
    // ---- Turkey ----
    ("tr-istanbul", "Istanbul", "إسطنبول", "İstanbul", "TR", 41.0082, 28.9784, "Turkey Standard Time"),
    ("tr-ankara", "Ankara", "أنقرة", "Ankara", "TR", 39.9334, 32.8597, "Turkey Standard Time"),
    ("tr-izmir", "Izmir", "إزمير", "İzmir", "TR", 38.4237, 27.1428, "Turkey Standard Time"),
    ("tr-bursa", "Bursa", "بورصة", "Bursa", "TR", 40.1885, 29.0610, "Turkey Standard Time"),
    ("tr-antalya", "Antalya", "أنطاليا", "Antalya", "TR", 36.8969, 30.7133, "Turkey Standard Time"),
    ("tr-konya", "Konya", "قونية", "Konya", "TR", 37.8746, 32.4932, "Turkey Standard Time"),
    ("tr-adana", "Adana", "أضنة", "Adana", "TR", 37.0000, 35.3213, "Turkey Standard Time"),
    ("tr-gaziantep", "Gaziantep", "غازي عنتاب", "Gaziantep", "TR", 37.0662, 37.3833, "Turkey Standard Time"),
    ("tr-kayseri", "Kayseri", "قيصري", "Kayseri", "TR", 38.7312, 35.4787, "Turkey Standard Time"),
    ("tr-trabzon", "Trabzon", "طرابزون", "Trabzon", "TR", 41.0027, 39.7168, "Turkey Standard Time"),
    ("tr-diyarbakir", "Diyarbakir", "ديار بكر", "Diyarbakır", "TR", 37.9144, 40.2306, "Turkey Standard Time"),
    ("tr-samsun", "Samsun", "سامسون", "Samsun", "TR", 41.2928, 36.3313, "Turkey Standard Time"),
    ("tr-erzurum", "Erzurum", "أرضروم", "Erzurum", "TR", 39.9043, 41.2679, "Turkey Standard Time"),
    ("tr-eskisehir", "Eskisehir", "إسكي شهير", "Eskişehir", "TR", 39.7767, 30.5206, "Turkey Standard Time"),
    ("tr-sanliurfa", "Sanliurfa", "شانلي أورفا", "Şanlıurfa", "TR", 37.1591, 38.7969, "Turkey Standard Time"),
    ("tr-malatya", "Malatya", "ملطية", "Malatya", "TR", 38.3552, 38.3095, "Turkey Standard Time"),
    // ---- Iran, Asia ----
    ("ir-tehran", "Tehran", "طهران", "Tahran", "IR", 35.6892, 51.3890, "Iran Standard Time"),
    ("ir-mashhad", "Mashhad", "مشهد", "Meşhed", "IR", 36.2605, 59.6168, "Iran Standard Time"),
    ("az-baku", "Baku", "باكو", "Bakü", "AZ", 40.4093, 49.8671, "Azerbaijan Standard Time"),
    ("uz-tashkent", "Tashkent", "طشقند", "Taşkent", "UZ", 41.2995, 69.2401, "West Asia Standard Time"),
    ("kz-almaty", "Almaty", "ألماتي", "Almatı", "KZ", 43.2220, 76.8512, "Central Asia Standard Time"),
    ("af-kabul", "Kabul", "كابل", "Kabil", "AF", 34.5553, 69.2075, "Afghanistan Standard Time"),
    ("pk-karachi", "Karachi", "كراتشي", "Karaçi", "PK", 24.8607, 67.0011, "Pakistan Standard Time"),
    ("pk-lahore", "Lahore", "لاهور", "Lahor", "PK", 31.5204, 74.3587, "Pakistan Standard Time"),
    ("pk-islamabad", "Islamabad", "إسلام آباد", "İslamabad", "PK", 33.6844, 73.0479, "Pakistan Standard Time"),
    ("in-delhi", "New Delhi", "نيودلهي", "Yeni Delhi", "IN", 28.6139, 77.2090, "India Standard Time"),
    ("in-mumbai", "Mumbai", "مومباي", "Mumbai", "IN", 19.0760, 72.8777, "India Standard Time"),
    ("in-hyderabad", "Hyderabad", "حيدر آباد", "Haydarabad", "IN", 17.3850, 78.4867, "India Standard Time"),
    ("bd-dhaka", "Dhaka", "دكا", "Dakka", "BD", 23.8103, 90.4125, "Bangladesh Standard Time"),
    ("my-kualalumpur", "Kuala Lumpur", "كوالالمبور", "Kuala Lumpur", "MY", 3.1390, 101.6869, "Singapore Standard Time"),
    ("sg-singapore", "Singapore", "سنغافورة", "Singapur", "SG", 1.3521, 103.8198, "Singapore Standard Time"),
    ("id-jakarta", "Jakarta", "جاكرتا", "Cakarta", "ID", -6.2088, 106.8456, "SE Asia Standard Time"),
    // ---- Africa ----
    ("ng-lagos", "Lagos", "لاغوس", "Lagos", "NG", 6.5244, 3.3792, "W. Central Africa Standard Time"),
    ("ng-kano", "Kano", "كانو", "Kano", "NG", 12.0022, 8.5920, "W. Central Africa Standard Time"),
    ("sn-dakar", "Dakar", "داكار", "Dakar", "SN", 14.7167, -17.4677, "Greenwich Standard Time"),
    ("so-mogadishu", "Mogadishu", "مقديشو", "Mogadişu", "SO", 2.0469, 45.3182, "E. Africa Standard Time"),
    ("et-addis", "Addis Ababa", "أديس أبابا", "Addis Ababa", "ET", 8.9806, 38.7578, "E. Africa Standard Time"),
    ("ke-nairobi", "Nairobi", "نيروبي", "Nairobi", "KE", -1.2921, 36.8219, "E. Africa Standard Time"),
    ("za-johannesburg", "Johannesburg", "جوهانسبرغ", "Johannesburg", "ZA", -26.2041, 28.0473, "South Africa Standard Time"),
    ("za-capetown", "Cape Town", "كيب تاون", "Cape Town", "ZA", -33.9249, 18.4241, "South Africa Standard Time"),
    // ---- Europe ----
    ("gb-london", "London", "لندن", "Londra", "GB", 51.5074, -0.1278, "GMT Standard Time"),
    ("gb-birmingham", "Birmingham", "برمنغهام", "Birmingham", "GB", 52.4862, -1.8904, "GMT Standard Time"),
    ("gb-manchester", "Manchester", "مانشستر", "Manchester", "GB", 53.4808, -2.2426, "GMT Standard Time"),
    ("ie-dublin", "Dublin", "دبلن", "Dublin", "IE", 53.3498, -6.2603, "GMT Standard Time"),
    ("fr-paris", "Paris", "باريس", "Paris", "FR", 48.8566, 2.3522, "Romance Standard Time"),
    ("fr-marseille", "Marseille", "مرسيليا", "Marsilya", "FR", 43.2965, 5.3698, "Romance Standard Time"),
    ("be-brussels", "Brussels", "بروكسل", "Brüksel", "BE", 50.8503, 4.3517, "Romance Standard Time"),
    ("es-madrid", "Madrid", "مدريد", "Madrid", "ES", 40.4168, -3.7038, "Romance Standard Time"),
    ("nl-amsterdam", "Amsterdam", "أمستردام", "Amsterdam", "NL", 52.3676, 4.9041, "W. Europe Standard Time"),
    ("de-berlin", "Berlin", "برلين", "Berlin", "DE", 52.5200, 13.4050, "W. Europe Standard Time"),
    ("de-frankfurt", "Frankfurt", "فرانكفورت", "Frankfurt", "DE", 50.1109, 8.6821, "W. Europe Standard Time"),
    ("de-munich", "Munich", "ميونخ", "Münih", "DE", 48.1351, 11.5820, "W. Europe Standard Time"),
    ("de-cologne", "Cologne", "كولونيا", "Köln", "DE", 50.9375, 6.9603, "W. Europe Standard Time"),
    ("at-vienna", "Vienna", "فيينا", "Viyana", "AT", 48.2082, 16.3738, "W. Europe Standard Time"),
    ("ch-zurich", "Zurich", "زيورخ", "Zürih", "CH", 47.3769, 8.5417, "W. Europe Standard Time"),
    ("it-rome", "Rome", "روما", "Roma", "IT", 41.9028, 12.4964, "W. Europe Standard Time"),
    ("it-milan", "Milan", "ميلانو", "Milano", "IT", 45.4642, 9.1900, "W. Europe Standard Time"),
    ("se-stockholm", "Stockholm", "ستوكهولم", "Stockholm", "SE", 59.3293, 18.0686, "W. Europe Standard Time"),
    ("no-oslo", "Oslo", "أوسلو", "Oslo", "NO", 59.9139, 10.7522, "W. Europe Standard Time"),
    ("dk-copenhagen", "Copenhagen", "كوبنهاغن", "Kopenhag", "DK", 55.6761, 12.5683, "Romance Standard Time"),
    ("ba-sarajevo", "Sarajevo", "سراييفو", "Saraybosna", "BA", 43.8563, 18.4131, "Central European Standard Time"),
    ("al-tirana", "Tirana", "تيرانا", "Tiran", "AL", 41.3275, 19.8187, "Central Europe Standard Time"),
    ("gr-athens", "Athens", "أثينا", "Atina", "GR", 37.9838, 23.7275, "GTB Standard Time"),
    ("ru-moscow", "Moscow", "موسكو", "Moskova", "RU", 55.7558, 37.6173, "Russian Standard Time"),
    ("ru-kazan", "Kazan", "قازان", "Kazan", "RU", 55.7887, 49.1221, "Russian Standard Time"),
    // ---- Americas & Oceania ----
    ("us-newyork", "New York", "نيويورك", "New York", "US", 40.7128, -74.0060, "Eastern Standard Time"),
    ("us-washington", "Washington, D.C.", "واشنطن", "Washington", "US", 38.9072, -77.0369, "Eastern Standard Time"),
    ("us-detroit", "Detroit", "ديترويت", "Detroit", "US", 42.3314, -83.0458, "Eastern Standard Time"),
    ("us-chicago", "Chicago", "شيكاغو", "Şikago", "US", 41.8781, -87.6298, "Central Standard Time"),
    ("us-houston", "Houston", "هيوستن", "Houston", "US", 29.7604, -95.3698, "Central Standard Time"),
    ("us-denver", "Denver", "دنفر", "Denver", "US", 39.7392, -104.9903, "Mountain Standard Time"),
    ("us-losangeles", "Los Angeles", "لوس أنجلوس", "Los Angeles", "US", 34.0522, -118.2437, "Pacific Standard Time"),
    ("ca-toronto", "Toronto", "تورونتو", "Toronto", "CA", 43.6532, -79.3832, "Eastern Standard Time"),
    ("ca-montreal", "Montreal", "مونتريال", "Montreal", "CA", 45.5017, -73.5673, "Eastern Standard Time"),
    ("br-saopaulo", "São Paulo", "ساو باولو", "São Paulo", "BR", -23.5505, -46.6333, "E. South America Standard Time"),
    ("au-sydney", "Sydney", "سيدني", "Sidney", "AU", -33.8688, 151.2093, "AUS Eastern Standard Time"),
    ("au-melbourne", "Melbourne", "ملبورن", "Melbourne", "AU", -37.8136, 144.9631, "AUS Eastern Standard Time"),
];

/// City by id.
pub fn by_id(id: &str) -> Option<&'static City> {
    CITIES.iter().find(|c| c.id == id)
}

/// First bundled city in a Windows time zone (for a first-run guess).
pub fn first_in_tz(tz: &str) -> Option<&'static City> {
    CITIES.iter().find(|c| c.tz.eq_ignore_ascii_case(tz))
}

/// Fold for search: lowercase, Turkish / Latin accents stripped, Arabic hamza / alef / teh
/// marbuta / alef maqsura forms unified, tashkeel and tatweel dropped.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let c = match c {
            'İ' | 'I' | 'ı' => 'i',
            'Ş' | 'ş' => 's',
            'Ç' | 'ç' => 'c',
            'Ğ' | 'ğ' => 'g',
            'Ö' | 'ö' => 'o',
            'Ü' | 'ü' => 'u',
            'ã' | 'â' | 'á' | 'à' | 'ä' => 'a',
            'é' | 'è' | 'ê' => 'e',
            'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
            'ة' => 'ه',
            'ى' => 'ي',
            'ؤ' => 'و',
            'ئ' => 'ي',
            '\u{0640}' => continue,
            c if ('\u{064B}'..='\u{065F}').contains(&c) || c == '\u{0670}' => continue,
            c => c,
        };
        out.extend(c.to_lowercase());
    }
    out
}

/// Cities matching `query` in any of their names or country code; prefix matches first.
pub fn search(query: &str) -> Vec<&'static City> {
    let q = fold(query.trim());
    if q.is_empty() {
        return CITIES.iter().collect();
    }
    let mut hits: Vec<(u8, &'static City)> = CITIES
        .iter()
        .filter_map(|c| {
            let names = [fold(c.en), fold(c.ar), fold(c.tr)];
            if names.iter().any(|n| !n.is_empty() && n.starts_with(&q)) {
                Some((0, c))
            } else if names.iter().any(|n| n.contains(&q)) || c.cc.eq_ignore_ascii_case(query.trim()) {
                Some((1, c))
            } else {
                None
            }
        })
        .collect();
    hits.sort_by_key(|h| h.0);
    hits.into_iter().map(|h| h.1).collect()
}

/// Is this the Egyptian zone key? (Used by tests and the default method.)
pub fn is_egypt_tz(tz: &str) -> bool {
    tz == EG
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_egyptian_governorate_capitals_present() {
        let eg = CITIES.iter().filter(|c| c.cc == "EG").count();
        assert!(eg >= 27, "{eg}");
        for id in ["eg-cairo", "eg-giza", "eg-alexandria", "eg-aswan", "eg-kharga", "eg-matruh", "eg-arish", "eg-tor", "eg-shibin"] {
            assert!(by_id(id).is_some(), "{id}");
        }
        assert!(CITIES.iter().filter(|c| c.cc == "EG").all(|c| is_egypt_tz(c.tz)));
    }

    #[test]
    fn ids_unique_and_coordinates_sane() {
        let mut ids: Vec<&str> = CITIES.iter().map(|c| c.id).collect();
        ids.sort();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n);
        for c in CITIES {
            assert!(c.lat.abs() <= 90.0 && c.lon.abs() <= 180.0, "{}", c.id);
            assert!(!c.ar.is_empty() && !c.tz.is_empty());
        }
    }

    #[test]
    fn search_in_three_languages() {
        assert_eq!(search("cai")[0].id, "eg-cairo");
        assert_eq!(search("القاهره")[0].id, "eg-cairo");
        assert_eq!(search("الاسكندرية")[0].id, "eg-alexandria");
        assert_eq!(search("istanbul")[0].id, "tr-istanbul");
        assert_eq!(search("Kudüs")[0].id, "ps-jerusalem");
        assert_eq!(search("mekke")[0].id, "sa-mecca");
        assert!(search("zzzz").is_empty());
        assert_eq!(first_in_tz("Turkey Standard Time").map(|c| c.id), Some("tr-istanbul"));
    }
}
