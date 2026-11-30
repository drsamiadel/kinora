//! The mobile page the phone opens: file list with sizes and previews, per-file download,
//! "download all" zip, optional upload to the PC, in Arabic (RTL), English or Turkish (from the
//! phone's language, switchable). Self-contained HTML: no external resources.

use serde_json::json;

use crate::http::{content_type, human_size, previewable_image};

/// One file as the page shows it.
#[derive(Clone, Debug)]
pub struct PageFile {
    /// File name.
    pub name: String,
    /// Size in bytes.
    pub size: u64,
}

/// Everything the page needs.
#[derive(Clone, Debug)]
pub struct PageData {
    /// PC name shown in the title.
    pub host: String,
    /// Files offered (index = URL index).
    pub files: Vec<PageFile>,
    /// Size of the "download all" zip, if more than one file.
    pub zip_size: Option<u64>,
    /// Uploads accepted?
    pub upload: bool,
    /// Largest upload, bytes.
    pub max_upload: u64,
    /// Seconds until the link stops working.
    pub seconds_left: u64,
    /// Initial language (`ar`, `en`, `tr`).
    pub lang: String,
}

/// Pick `ar` / `tr` / `en` from an `Accept-Language` header (first supported wins).
pub fn pick_lang(accept: Option<&str>, fallback: &str) -> String {
    if let Some(a) = accept {
        for part in a.split(',') {
            let tag = part.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            let primary = tag.split('-').next().unwrap_or("");
            if matches!(primary, "ar" | "en" | "tr") {
                return primary.to_owned();
            }
        }
    }
    if matches!(fallback, "ar" | "en" | "tr") {
        fallback.to_owned()
    } else {
        "en".into()
    }
}

/// JSON safe to put inside `<script>` (no `</script>` break-out, no HTML comment tricks).
pub fn script_json(v: &serde_json::Value) -> String {
    v.to_string().replace('<', "\\u003c").replace('>', "\\u003e").replace('&', "\\u0026").replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
}

/// The HTML page.
pub fn render(d: &PageData) -> String {
    let files: Vec<serde_json::Value> = d
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            json!({
                "i": i,
                "name": f.name,
                "size": f.size,
                "human": human_size(f.size),
                "type": content_type(&f.name),
                "preview": previewable_image(&f.name) && f.size <= 25_000_000,
            })
        })
        .collect();
    let data = json!({
        "host": d.host,
        "files": files,
        "zip": d.zip_size.map(human_size),
        "upload": d.upload,
        "maxUpload": d.max_upload,
        "maxUploadHuman": human_size(d.max_upload),
        "left": d.seconds_left,
        "lang": d.lang,
    });
    TEMPLATE.replace("__DATA__", &script_json(&data))
}

const TEMPLATE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="color-scheme" content="dark light">
<meta name="robots" content="noindex">
<title>Kinora</title>
<style>
:root{--bg:#0e0e12;--panel:#16161c;--raise:#1f1f27;--line:#2a2933;--fg:#ecebf1;--muted:#8e8c9c;--accent:#8b6cff;--ok:#34c38f;--bad:#ff4d3d}
@media (prefers-color-scheme: light){:root{--bg:#f4f3f8;--panel:#fff;--raise:#eceaf3;--line:#dddbe6;--fg:#16161c;--muted:#6b6979}}
*{box-sizing:border-box}
html,body{margin:0;background:var(--bg);color:var(--fg);font:16px/1.45 system-ui,-apple-system,"Segoe UI",Roboto,"Noto Sans Arabic",Tahoma,sans-serif}
main{max-width:640px;margin:0 auto;padding:18px 16px calc(28px + env(safe-area-inset-bottom))}
header{display:flex;align-items:center;gap:12px;margin:6px 0 18px}
.logo{width:40px;height:40px;border-radius:12px;background:linear-gradient(135deg,#8b6cff,#3d7bff);display:grid;place-items:center;color:#fff;font-weight:700;font-size:20px;flex:none}
h1{font-size:19px;margin:0}
.sub{color:var(--muted);font-size:13.5px}
.langs{margin-inline-start:auto;display:flex;gap:4px}
.langs button{background:var(--raise);color:var(--muted);border:0;border-radius:8px;padding:6px 9px;font:inherit;font-size:13px}
.langs button.on{background:var(--fg);color:var(--bg)}
.card{background:var(--panel);border:1px solid var(--line);border-radius:16px;padding:6px;margin-bottom:14px}
.row{display:flex;align-items:center;gap:12px;padding:10px;border-radius:12px}
.row+.row{border-top:1px solid var(--line);border-radius:0}
.thumb{width:48px;height:48px;border-radius:10px;background:var(--raise);flex:none;object-fit:cover;display:grid;place-items:center;color:var(--muted);font-size:11px;font-weight:700;text-transform:uppercase;overflow:hidden}
.meta{flex:1;min-width:0}
.name{white-space:nowrap;overflow:hidden;text-overflow:ellipsis;unicode-bidi:plaintext}
.size{color:var(--muted);font-size:13px}
a.btn,button.btn{display:inline-flex;align-items:center;justify-content:center;gap:8px;background:var(--raise);color:var(--fg);text-decoration:none;border:0;border-radius:12px;padding:10px 14px;font:inherit;font-size:14.5px;font-weight:600;flex:none}
.primary{background:var(--accent)!important;color:#fff!important;width:100%;padding:14px!important;font-size:16px!important;margin-bottom:14px}
h2{font-size:15px;margin:18px 4px 8px;color:var(--muted);font-weight:600}
.drop{border:2px dashed var(--line);border-radius:16px;padding:20px;text-align:center;color:var(--muted)}
.drop input{display:none}
.bar{height:6px;background:var(--raise);border-radius:4px;overflow:hidden;margin-top:6px}
.bar i{display:block;height:100%;width:0;background:var(--accent);transition:width .2s}
.ok{color:var(--ok)}.bad{color:var(--bad)}
footer{color:var(--muted);font-size:13px;text-align:center;margin-top:20px}
.svg{width:20px;height:20px;fill:none;stroke:currentColor;stroke-width:2;stroke-linecap:round;stroke-linejoin:round}
</style>
</head>
<body>
<main>
<header>
  <div class="logo">K</div>
  <div><h1 id="t-title"></h1><div class="sub" id="t-sub"></div></div>
  <div class="langs"><button data-l="ar">ع</button><button data-l="en">EN</button><button data-l="tr">TR</button></div>
</header>
<a class="btn primary" id="all" href="all.zip" download></a>
<div class="card" id="list"></div>
<section id="up" hidden>
  <h2 id="t-up"></h2>
  <label class="drop" id="drop"><input type="file" id="pick" multiple><span id="t-pick"></span><div class="size" id="t-max"></div></label>
  <div class="card" id="uplist" hidden></div>
</section>
<footer id="foot"></footer>
</main>
<script>
const D = __DATA__;
const S = {
 en:{title:"Files from Kinora",sub:n=>n+" on your network",all:z=>"Download all ("+z+")",dl:"Download",files:n=>n==1?"1 file":n+" files",
     up:"Send files to the PC",pick:"Tap to choose photos or files",max:m=>"Up to "+m+" per file",
     done:"Sent",fail:"Failed",big:"Too large",left:m=>"This link stops working in "+m+" min. It only works on this Wi-Fi network.",
     over:"This link has expired. Ask for a new QR code on the PC.",none:"No files to download here."},
 ar:{title:"ملفات من Kinora",sub:n=>n+" على شبكتك",all:z=>"تنزيل الكل ("+z+")",dl:"تنزيل",files:n=>n==1?"ملف واحد":n+" ملفات",
     up:"إرسال ملفات إلى الكمبيوتر",pick:"اضغط لاختيار صور أو ملفات",max:m=>"حتى "+m+" لكل ملف",
     done:"تم الإرسال",fail:"فشل",big:"كبير جدًا",left:m=>"يتوقف هذا الرابط بعد "+m+" دقيقة. يعمل على شبكة Wi-Fi هذه فقط.",
     over:"انتهت صلاحية هذا الرابط. اطلب رمز QR جديدًا من الكمبيوتر.",none:"لا توجد ملفات للتنزيل هنا."},
 tr:{title:"Kinora'dan dosyalar",sub:n=>n+" ağınızda",all:z=>"Tümünü indir ("+z+")",dl:"İndir",files:n=>n+" dosya",
     up:"Bilgisayara dosya gönder",pick:"Fotoğraf veya dosya seçmek için dokunun",max:m=>"Dosya başına en fazla "+m,
     done:"Gönderildi",fail:"Başarısız",big:"Çok büyük",left:m=>"Bu bağlantı "+m+" dk sonra çalışmayı durdurur. Yalnızca bu Wi-Fi ağında çalışır.",
     over:"Bu bağlantının süresi doldu. Bilgisayardan yeni bir QR kodu isteyin.",none:"Burada indirilecek dosya yok."}
};
let L = S[D.lang] ? D.lang : "en";
const $ = id => document.getElementById(id);
const esc = s => String(s).replace(/[&<>"']/g, c => ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"}[c]));
const dlIcon = '<svg class="svg" viewBox="0 0 24 24"><path d="M12 4v11M7 10l5 5 5-5M5 20h14"/></svg>';
const ends = Date.now() + D.left * 1000;
function ext(n){const i=n.lastIndexOf(".");return i>0?n.slice(i+1,i+5):"?"}
function render(){
  const s = S[L];
  document.documentElement.lang = L; document.documentElement.dir = L == "ar" ? "rtl" : "ltr";
  document.querySelectorAll(".langs button").forEach(b => b.classList.toggle("on", b.dataset.l == L));
  $("t-title").textContent = s.title;
  $("t-sub").textContent = s.sub(D.host) + " · " + s.files(D.files.length);
  const all = $("all");
  all.hidden = !D.zip; if (D.zip) all.innerHTML = dlIcon + esc(s.all(D.zip));
  $("list").innerHTML = D.files.length ? D.files.map(f =>
    '<div class="row">' + (f.preview ? '<img class="thumb" loading="lazy" alt="" src="f/'+f.i+'">' : '<div class="thumb">'+esc(ext(f.name))+'</div>') +
    '<div class="meta"><div class="name" dir="auto">'+esc(f.name)+'</div><div class="size">'+esc(f.human)+'</div></div>' +
    '<a class="btn" href="f/'+f.i+'?dl=1" download="'+esc(f.name)+'" aria-label="'+esc(s.dl)+'">'+dlIcon+'</a></div>').join("")
    : '<div class="row size">'+esc(s.none)+'</div>';
  $("list").hidden = !D.files.length && D.upload;
  $("up").hidden = !D.upload;
  $("t-up").textContent = s.up; $("t-pick").textContent = s.pick; $("t-max").textContent = s.max(D.maxUploadHuman);
  tick();
}
function tick(){
  const s = S[L], left = Math.max(0, Math.ceil((ends - Date.now()) / 60000));
  $("foot").textContent = left > 0 ? s.left(left) : s.over;
}
document.querySelectorAll(".langs button").forEach(b => b.onclick = () => { L = b.dataset.l; render(); });
setInterval(tick, 15000);
$("pick").onchange = async e => {
  const list = $("uplist"); list.hidden = false;
  for (const f of e.target.files) {
    const row = document.createElement("div"); row.className = "row";
    row.innerHTML = '<div class="meta"><div class="name" dir="auto"></div><div class="bar"><i></i></div></div><div class="size"></div>';
    row.querySelector(".name").textContent = f.name; list.prepend(row);
    const bar = row.querySelector("i"), st = row.querySelector(".size");
    if (f.size > D.maxUpload) { st.textContent = S[L].big; st.className = "size bad"; continue; }
    await new Promise(res => {
      const x = new XMLHttpRequest();
      x.open("POST", "upload?name=" + encodeURIComponent(f.name));
      x.upload.onprogress = p => { if (p.lengthComputable) bar.style.width = (100 * p.loaded / p.total) + "%"; };
      x.onload = () => { const ok = x.status == 201; st.textContent = ok ? S[L].done : S[L].fail; st.className = "size " + (ok ? "ok" : "bad"); if (ok) bar.style.width = "100%"; res(); };
      x.onerror = () => { st.textContent = S[L].fail; st.className = "size bad"; res(); };
      x.send(f);
    });
  }
  e.target.value = "";
};
render();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_choice() {
        assert_eq!(pick_lang(Some("ar-EG,ar;q=0.9,en;q=0.8"), "en"), "ar");
        assert_eq!(pick_lang(Some("de-DE,tr;q=0.8"), "en"), "tr");
        assert_eq!(pick_lang(Some("fr"), "ar"), "ar");
        assert_eq!(pick_lang(None, "xx"), "en");
    }

    #[test]
    fn page_escapes_names() {
        let d = PageData {
            host: "PC".into(),
            files: vec![PageFile { name: "</script><img src=x onerror=alert(1)>.png".into(), size: 10 }, PageFile { name: "ملف.pdf".into(), size: 2_000_000 }],
            zip_size: Some(2_000_100),
            upload: true,
            max_upload: 1_000_000,
            seconds_left: 600,
            lang: "ar".into(),
        };
        let html = render(&d);
        assert!(!html.contains("</script><img"));
        assert!(html.contains("\\u003c/script\\u003e"));
        assert!(html.contains("ملف.pdf"));
        assert!(html.contains("\"lang\":\"ar\""));
        assert!(html.contains("\"zip\":\"2.0 MB\""));
        assert_eq!(html.matches("</script>").count(), 1);
    }
}
