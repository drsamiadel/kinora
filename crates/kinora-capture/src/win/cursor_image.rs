//! Grab the current cursor bitmap with correct alpha (works for monochrome and color cursors).

use windows::core::PCWSTR;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetObjectW, ReleaseDC, SelectObject,
    BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetIconInfo, LoadCursorW, DI_NORMAL, HCURSOR, HICON, ICONINFO, IDC_APPSTARTING, IDC_ARROW, IDC_CROSS,
    IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT,
};

pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub rgba: Vec<u8>,
}

pub fn system_kind(h: HCURSOR) -> Option<String> {
    let table: [(PCWSTR, &str); 11] = [
        (IDC_ARROW, "arrow"),
        (IDC_HAND, "hand"),
        (IDC_IBEAM, "ibeam"),
        (IDC_WAIT, "wait"),
        (IDC_APPSTARTING, "appstarting"),
        (IDC_CROSS, "cross"),
        (IDC_SIZEALL, "sizeall"),
        (IDC_SIZEWE, "sizewe"),
        (IDC_SIZENS, "sizens"),
        (IDC_SIZENWSE, "sizenwse"),
        (IDC_SIZENESW, "sizenesw"),
    ];
    for (id, name) in table {
        if let Ok(c) = unsafe { LoadCursorW(None, id) } {
            if c.0 == h.0 {
                return Some(name.to_string());
            }
        }
    }
    None
}

pub fn capture_cursor(h: HCURSOR) -> Option<Bitmap> {
    unsafe {
        let mut ii = ICONINFO::default();
        GetIconInfo(HICON(h.0), &mut ii).ok()?;
        let mut bm = BITMAP::default();
        GetObjectW(HGDIOBJ(ii.hbmMask.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        let w = bm.bmWidth.max(1);
        let hgt = if ii.hbmColor.is_invalid() { bm.bmHeight / 2 } else { bm.bmHeight }.max(1);
        let (hot_x, hot_y) = (ii.xHotspot, ii.yHotspot);

        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -hgt,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok();
        let n = (w * hgt * 4) as usize;
        let mut on_black = vec![0u8; n];
        let mut on_white = vec![0u8; n];
        if let Some(dib) = dib {
            let old = SelectObject(mem, HGDIOBJ(dib.0));
            for (bg, out) in [(0u8, &mut on_black), (255u8, &mut on_white)] {
                std::ptr::write_bytes(bits as *mut u8, bg, n);
                let _ = DrawIconEx(mem, 0, 0, HICON(h.0), w, hgt, 0, None, DI_NORMAL);
                std::ptr::copy_nonoverlapping(bits as *const u8, out.as_mut_ptr(), n);
            }
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(dib.0));
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
        let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));

        // alpha = 1 - (white - black); color = black / alpha
        let mut rgba = vec![0u8; n];
        let mut any = false;
        for i in (0..n).step_by(4) {
            let mut diff = 0u32;
            for c in 0..3 {
                diff = diff.max(on_white[i + c].saturating_sub(on_black[i + c]) as u32);
            }
            let a = 255 - diff.min(255);
            if a > 0 {
                any = true;
                let un = |v: u8| ((v as u32 * 255 + a / 2) / a).min(255) as u8;
                rgba[i] = un(on_black[i + 2]);
                rgba[i + 1] = un(on_black[i + 1]);
                rgba[i + 2] = un(on_black[i]);
                rgba[i + 3] = a as u8;
            }
        }
        if !any {
            return None;
        }
        Some(Bitmap { width: w as u32, height: hgt as u32, hot_x, hot_y, rgba })
    }
}
