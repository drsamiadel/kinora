//! File shelf: drop files on the notch to park them (`IDropTarget`), drag them out again
//! (shell data object + `SHDoDragDrop`), open with a click, clear with one button. The parked
//! paths survive restarts in `<data dir>\shelf.txt`.
//!
//! The drop target is called by OLE from the shell thread's message loop; it only reads the
//! dropped data and hands it to the notch with [`with`]. Drag-out runs a modal OLE loop, so it
//! runs outside the notch state ([`drag_out`] is deferred by the core).

use std::cell::Cell;

use kinora_shell_core::gfx::Align;
use kinora_shell_core::runtime;
use kinora_shell_core::{settings, tr, trf, util};
use windows::core::{implement, Ref, Result, PCWSTR};
use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows::Win32::System::Com::{CoTaskMemFree, IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    IDropSource, IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY,
    DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{DragQueryFileW, IShellItemArray, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName, BHID_DataObject, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect, PostMessageW};

use crate::island::with;
use crate::view::*;

const VISIBLE: usize = 6;
const WM_MOUSELEAVE: u32 = 0x02A3;

thread_local! {
    /// A drag-out is running (our own window must not accept it).
    static DRAGGING: Cell<bool> = const { Cell::new(false) };
    /// The current drag over the notch carries files.
    static CAN_DROP: Cell<bool> = const { Cell::new(false) };
}

fn list_path() -> std::path::PathBuf {
    util::data_dir().join("shelf.txt")
}

fn exists(p: &str) -> bool {
    let w = util::wide(p);
    unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) != INVALID_FILE_ATTRIBUTES }
}

fn file_name(p: &str) -> &str {
    let n = p.rsplit(['\\', '/']).next().unwrap_or(p);
    if n.is_empty() {
        p
    } else {
        n
    }
}

fn hdrop_format() -> FORMATETC {
    FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

fn has_files(d: Option<&IDataObject>) -> bool {
    d.is_some_and(|d| unsafe { d.QueryGetData(&hdrop_format()) }.is_ok())
}

fn files_of(d: &IDataObject) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let Ok(mut stg) = d.GetData(&hdrop_format()) else { return out };
        let g = stg.u.hGlobal;
        let p = GlobalLock(g);
        if !p.is_null() {
            let h = HDROP(p);
            let n = DragQueryFileW(h, 0xFFFF_FFFF, None).min(200);
            for i in 0..n {
                let len = DragQueryFileW(h, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                DragQueryFileW(h, i, Some(&mut buf));
                let s = util::from_wide(&buf);
                if !s.is_empty() {
                    out.push(s);
                }
            }
            let _ = GlobalUnlock(g);
        }
        ReleaseStgMedium(&mut stg);
    }
    out
}

fn effect(allowed: DROPEFFECT) -> DROPEFFECT {
    if !CAN_DROP.get() || DRAGGING.get() {
        DROPEFFECT_NONE
    } else if allowed.0 & DROPEFFECT_COPY.0 != 0 {
        DROPEFFECT_COPY
    } else if allowed.0 & DROPEFFECT_LINK.0 != 0 {
        DROPEFFECT_LINK
    } else {
        DROPEFFECT_NONE
    }
}

fn set_effect(p: *mut DROPEFFECT, v: impl FnOnce(DROPEFFECT) -> DROPEFFECT) {
    if !p.is_null() {
        // SAFETY: OLE passes a valid in/out pointer.
        unsafe { *p = v(*p) };
    }
}

#[implement(IDropTarget)]
struct ShelfDrop;

impl IDropTarget_Impl for ShelfDrop_Impl {
    fn DragEnter(&self, d: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, eff: *mut DROPEFFECT) -> Result<()> {
        let can = settings::get_bool("notch.shelf", true) && has_files(d.as_ref());
        CAN_DROP.set(can);
        set_effect(eff, effect);
        if can && !DRAGGING.get() {
            with(|n, c| {
                n.acts.shelf.drag_over = true;
                c.update();
            });
        }
        Ok(())
    }
    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, eff: *mut DROPEFFECT) -> Result<()> {
        set_effect(eff, effect);
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        with(|n, _| {
            if n.acts.shelf.drag_over {
                n.acts.shelf.drag_over = false;
                // Give the shape a moment: leaving often happens while the notch still grows.
                runtime::after(200, || with(|_, c| c.update()));
            }
        });
        Ok(())
    }
    fn Drop(&self, d: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, eff: *mut DROPEFFECT) -> Result<()> {
        let ok = CAN_DROP.get() && !DRAGGING.get();
        set_effect(eff, |e| if ok { effect(e) } else { DROPEFFECT_NONE });
        let files = if ok { d.as_ref().map(files_of).unwrap_or_default() } else { Vec::new() };
        with(move |n, c| {
            let s = &mut n.acts.shelf;
            s.drag_over = false;
            if !files.is_empty() {
                s.add(files);
                s.scroll = s.files.len().saturating_sub(VISIBLE);
                c.select(Act::Shelf);
                c.peek(Act::Shelf, 2500);
            }
            c.update();
        });
        Ok(())
    }
}

/// Drag `paths` out of the shelf. Runs outside the notch state (modal OLE loop).
pub fn drag_out(hwnd: HWND, paths: Vec<String>) {
    if paths.is_empty() || DRAGGING.get() {
        return;
    }
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
    for p in &paths {
        let w = util::wide(p);
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        if unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None) }.is_ok() && !pidl.is_null() {
            pidls.push(pidl);
        }
    }
    if pidls.is_empty() {
        return;
    }
    let refs: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const ITEMIDLIST).collect();
    let dobj: Option<IDataObject> = unsafe {
        SHCreateShellItemArrayFromIDLists(&refs)
            .ok()
            .and_then(|arr: IShellItemArray| arr.BindToHandler::<_, IDataObject>(None, &BHID_DataObject).ok())
    };
    for p in pidls {
        unsafe { CoTaskMemFree(Some(p as *const _)) };
    }
    let Some(dobj) = dobj else { return };
    DRAGGING.set(true);
    with(|_, c| c.update());
    let r = unsafe { SHDoDragDrop(Some(hwnd), &dobj, None::<&IDropSource>, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK) };
    DRAGGING.set(false);
    // Optimised moves report DROPEFFECT_NONE: a file that vanished was moved.
    let dropped = matches!(r, Ok(e) if e != DROPEFFECT_NONE);
    with(move |n, c| {
        let keep = settings::get_bool("notch.shelf.keep", false);
        let s = &mut n.acts.shelf;
        let before = s.files.len();
        for p in &paths {
            if !exists(p) || (dropped && !keep) {
                s.files.retain(|f| f != p);
            }
        }
        if s.files.len() != before {
            s.save();
        }
        c.update();
        c.redraw();
    });
    // The OLE drag loop swallowed the mouse: if the pointer ended up elsewhere, collapse.
    unsafe {
        let mut pt = Default::default();
        let mut wr = Default::default();
        if GetCursorPos(&mut pt).is_ok() && GetWindowRect(hwnd, &mut wr).is_ok() {
            let inside = pt.x >= wr.left && pt.x < wr.right && pt.y >= wr.top && pt.y < wr.bottom;
            if !inside {
                let _ = PostMessageW(Some(hwnd), WM_MOUSELEAVE, Default::default(), Default::default());
            }
        }
    }
}

#[derive(Default)]
pub struct Shelf {
    files: Vec<String>,
    started: bool,
    loaded: bool,
    drag_over: bool,
    scroll: usize,
    target: Option<IDropTarget>,
}

impl Shelf {
    fn save(&self) {
        let mut o = String::new();
        for f in &self.files {
            o.push_str(f);
            o.push('\n');
        }
        if let Err(e) = util::write_atomic(&list_path(), o.as_bytes()) {
            util::log(format!("notch: could not save shelf.txt ({e})"));
        }
    }

    fn load(&mut self) {
        self.files = util::read_text(&list_path())
            .map(|s| s.lines().map(|l| l.trim_end_matches('\r').to_owned()).filter(|l| !l.is_empty() && exists(l)).collect())
            .unwrap_or_default();
    }

    fn add(&mut self, paths: Vec<String>) {
        for p in paths {
            let lp = p.to_lowercase();
            if !self.files.iter().any(|f| f.to_lowercase() == lp) {
                self.files.push(p);
            }
        }
        self.save();
    }

    pub fn start(&mut self, hwnd: HWND) {
        if self.started || hwnd.is_invalid() {
            return;
        }
        if !self.loaded {
            self.load();
            self.loaded = true;
        }
        let t: IDropTarget = ShelfDrop.into();
        if let Err(e) = unsafe { RegisterDragDrop(hwnd, &t) } {
            util::log(format!("notch: RegisterDragDrop failed ({e})"));
        }
        self.target = Some(t);
        self.started = true;
    }

    pub fn stop(&mut self, hwnd: HWND) {
        if !self.started {
            return;
        }
        self.started = false;
        if !hwnd.is_invalid() {
            unsafe {
                let _ = RevokeDragDrop(hwnd);
            }
        }
        self.target = None;
        self.drag_over = false;
    }
}

impl Activity for Shelf {
    fn active(&self) -> bool {
        self.started && settings::get_bool("notch.shelf", true) && (!self.files.is_empty() || self.drag_over || DRAGGING.get())
    }
    fn urgency(&self) -> i32 {
        if self.drag_over || (DRAGGING.get() && self.started) {
            90
        } else {
            0
        }
    }
    fn compact_width(&self) -> f32 {
        200.0
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let (ac, fg) = (v.accent(a), v.fg(a));
        v.icon("\u{E7B8}", v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), ac, 13.0);
        let n = self.files.len();
        let t = if self.drag_over {
            tr("Drop to park")
        } else if n == 1 {
            trf!("%d file", n)
        } else {
            trf!("%d files", n)
        };
        v.label(&t, v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), fg, 12.0);
    }
    fn expanded_size(&self) -> (f32, f32) {
        if self.drag_over {
            (400.0, 120.0)
        } else {
            (450.0, 150.0)
        }
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        if self.drag_over {
            let ac = v.accent(a);
            v.fill_round(r, 14.0, v.accent(a * 0.18));
            dashed_round(v, rc(r.left + 1.0, r.top + 1.0, r.right - 1.0, r.bottom - 1.0), 14.0, ac, 1.5);
            v.icon("\u{E896}", rc(r.left, r.top + 14.0, r.right, r.top + 50.0), ac, 24.0);
            v.label_ex(&tr("Drop to park files here"), rc(r.left, r.top + 54.0, r.right, r.top + 76.0), fg, 13.0, true, Align::Center, false);
            return;
        }
        v.label_b(&tr("Shelf"), v.mir(rc(r.left, r.top, r.left + 120.0, r.top + 24.0), r), dim, 12.0);
        let all = v.mir(rc(r.right - 190.0, r.top, r.right - 90.0, r.top + 24.0), r);
        v.chip(-99, all, Some("\u{E8B3}"), &tr("Drag all"), a, false);
        v.region(99, all, Hit::Drag); // registered last: wins over the chip's button region
        v.chip(98, v.mir(rc(r.right - 84.0, r.top, r.right, r.top + 24.0), r), Some("\u{E894}"), &tr("Clear"), a, false);
        let y = r.top + 32.0;
        let tw = (r.right - r.left) / VISIBLE as f32;
        self.scroll = self.scroll.min(self.files.len().saturating_sub(VISIBLE));
        v.region(97, rc(r.left, y, r.right, r.bottom), Hit::Button); // wheel scrolling
        let px = (48.0 * v.c.scale() * ui()).round() as i32;
        for k in 0..VISIBLE {
            let i = self.scroll + k;
            let Some(p) = self.files.get(i).cloned() else { break };
            let kf = k as f32;
            let tile = v.mir(rc(r.left + kf * tw + 2.0, y, r.left + (kf + 1.0) * tw - 2.0, r.bottom), r);
            v.region(100 + i as i32, tile, Hit::Drag);
            let hov = v.hover(tile);
            if hov {
                let f = v.fill(a);
                v.fill_round(tile, 10.0, f);
            }
            let cx = (tile.left + tile.right) / 2.0;
            let ir = rc(cx - 18.0, tile.top + 6.0, cx + 18.0, tile.top + 42.0);
            match v.c.icon_for_path(&p, px) {
                Some(b) => v.c.draw_bitmap(&b, ir, a),
                None => v.icon("\u{E8A5}", ir, dim, 22.0),
            }
            v.label_ex(file_name(&p), rc(tile.left + 4.0, tile.top + 44.0, tile.right - 4.0, tile.bottom - 2.0), dim, 10.0, false, Align::Center, true);
            if hov {
                v.button(200 + i as i32, rc(tile.right - 20.0, tile.top + 2.0, tile.right - 2.0, tile.top + 20.0), "\u{E711}", 8.0, a, true);
            }
        }
        if self.files.len() > VISIBLE {
            if self.scroll > 0 {
                v.icon("\u{E76B}", v.mir(rc(r.left - 14.0, y + 16.0, r.left, y + 40.0), r), faint, 9.0);
            }
            if self.scroll + VISIBLE < self.files.len() {
                v.icon("\u{E76C}", v.mir(rc(r.right, y + 16.0, r.right + 14.0, y + 40.0), r), faint, 9.0);
            }
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        let n = self.files.len();
        match id {
            98 => {
                self.files.clear();
                self.scroll = 0;
                self.save();
                c.update();
            }
            100..=199 if ((id - 100) as usize) < n => {
                util::open(&self.files[(id - 100) as usize], "", false);
            }
            200..=299 if ((id - 200) as usize) < n => {
                self.files.remove((id - 200) as usize);
                self.save();
                c.update();
            }
            _ => {}
        }
    }
    fn on_right_click(&mut self, _c: &mut Ctl, id: i32) {
        if (100..200).contains(&id) {
            if let Some(p) = self.files.get((id - 100) as usize) {
                // Right-click: show the file in Explorer.
                util::open("explorer.exe", &format!("/select,\"{p}\""), false);
            }
        }
    }
    fn on_drag_out(&mut self, c: &mut Ctl, id: i32) {
        if id == 99 {
            c.drag_out(self.files.clone());
        } else if let Some(p) = id.checked_sub(100).and_then(|i| self.files.get(i as usize)).filter(|_| id < 200) {
            c.drag_out(vec![p.clone()]);
        }
    }
    fn on_wheel(&mut self, c: &mut Ctl, id: i32, d: f32) -> bool {
        if (id != 97 && !(100..300).contains(&id)) || self.files.len() <= VISIBLE {
            return false;
        }
        let max = (self.files.len() - VISIBLE) as i32;
        self.scroll = (self.scroll as i32 - d as i32).clamp(0, max) as usize;
        c.redraw();
        true
    }
}
