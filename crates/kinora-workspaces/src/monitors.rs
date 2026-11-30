//! Monitor remapping (pure): which current monitor plays the role of each saved one.
//!
//! Rules, strongest first; every current monitor is used at most once until the last rule:
//! 1. same monitor device path and resolution;
//! 2. same monitor device path (resolution changed);
//! 3. same GDI device name (`\\.\DISPLAYn`) and resolution;
//! 4. same rectangle on the desktop (same place and size);
//! 5. primary ↔ primary;
//! 6. the rest in left-to-right (then top-to-bottom) order;
//! 7. saved monitors left over (fewer monitors now): the current monitor whose centre is nearest
//!    to where the saved one was, so "the right screen" falls back to the rightmost screen.

use crate::model::MonitorSig;

/// For each saved monitor, the index of the current monitor to use. `current` must not be empty
/// (returns all zeros when it is).
pub fn remap(saved: &[MonitorSig], current: &[MonitorSig]) -> Vec<usize> {
    if current.is_empty() {
        return vec![0; saved.len()];
    }
    let mut map: Vec<Option<usize>> = vec![None; saved.len()];
    let mut used = vec![false; current.len()];

    let pass = |map: &mut Vec<Option<usize>>, used: &mut Vec<bool>, eq: &dyn Fn(&MonitorSig, &MonitorSig) -> bool| {
        for (si, s) in saved.iter().enumerate() {
            if map[si].is_some() {
                continue;
            }
            if let Some(ci) = (0..current.len()).find(|&ci| !used[ci] && eq(s, &current[ci])) {
                map[si] = Some(ci);
                used[ci] = true;
            }
        }
    };

    let id_eq = |a: &MonitorSig, b: &MonitorSig| !a.device_id.is_empty() && a.device_id.eq_ignore_ascii_case(&b.device_id);
    let dev_eq = |a: &MonitorSig, b: &MonitorSig| !a.device.is_empty() && a.device.eq_ignore_ascii_case(&b.device);
    let res_eq = |a: &MonitorSig, b: &MonitorSig| a.resolution() == b.resolution();
    pass(&mut map, &mut used, &|a, b| id_eq(a, b) && res_eq(a, b));
    pass(&mut map, &mut used, &|a, b| id_eq(a, b));
    // A GDI name only counts when the saved monitor had no device path, or the current one has
    // none: otherwise DISPLAY numbers are just reshuffled between different monitors.
    pass(&mut map, &mut used, &|a, b| dev_eq(a, b) && res_eq(a, b) && (a.device_id.is_empty() || b.device_id.is_empty()));
    pass(&mut map, &mut used, &|a, b| !a.rect.is_empty() && a.rect == b.rect);
    pass(&mut map, &mut used, &|a, b| a.primary && b.primary);

    // Rank order for the rest.
    let key = |m: &MonitorSig| (m.rect.l, m.rect.t);
    let mut rest_s: Vec<usize> = (0..saved.len()).filter(|&i| map[i].is_none()).collect();
    rest_s.sort_by_key(|&i| key(&saved[i]));
    let mut rest_c: Vec<usize> = (0..current.len()).filter(|&i| !used[i]).collect();
    rest_c.sort_by_key(|&i| key(&current[i]));
    for (si, ci) in rest_s.iter().zip(rest_c.iter()) {
        map[*si] = Some(*ci);
        used[*ci] = true;
    }

    // Leftovers: nearest current monitor, measured in the saved layout's coordinates relative to
    // its primary monitor (the desktop origin moves when monitors come and go).
    let s_origin = saved.iter().find(|m| m.primary).map(|m| (m.rect.l, m.rect.t)).unwrap_or((0, 0));
    let c_origin = current.iter().find(|m| m.primary).map(|m| (m.rect.l, m.rect.t)).unwrap_or((0, 0));
    for si in 0..saved.len() {
        if map[si].is_some() {
            continue;
        }
        let (sx, sy) = saved[si].rect.center();
        let (sx, sy) = ((sx - s_origin.0) as i64, (sy - s_origin.1) as i64);
        let best = (0..current.len())
            .min_by_key(|&ci| {
                let (cx, cy) = current[ci].rect.center();
                let (cx, cy) = ((cx - c_origin.0) as i64, (cy - c_origin.1) as i64);
                (cx - sx).pow(2) + (cy - sy).pow(2)
            })
            .unwrap_or(0);
        map[si] = Some(best);
    }
    map.into_iter().map(|m| m.unwrap_or(0)).collect()
}

/// Was the saved layout restored on exactly the same monitors (nothing remapped)?
pub fn same_layout(saved: &[MonitorSig], current: &[MonitorSig]) -> bool {
    saved.len() == current.len()
        && remap(saved, current).iter().enumerate().all(|(si, &ci)| {
            let (s, c) = (&saved[si], &current[ci]);
            s.resolution() == c.resolution() && (s.device_id.eq_ignore_ascii_case(&c.device_id) || s.rect == c.rect)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::IRect;

    fn mon(device: &str, id: &str, l: i32, t: i32, w: i32, h: i32, primary: bool) -> MonitorSig {
        MonitorSig {
            device: device.into(),
            device_id: id.into(),
            name: String::new(),
            rect: IRect::new(l, t, l + w, t + h),
            work: IRect::new(l, t, l + w, t + h - 48),
            scale: 1.0,
            primary,
        }
    }

    fn two() -> Vec<MonitorSig> {
        vec![mon(r"\\.\DISPLAY1", "LG#1", 0, 0, 2560, 1440, true), mon(r"\\.\DISPLAY2", "DELL#2", 2560, 0, 1920, 1080, false)]
    }

    #[test]
    fn same_layout_maps_to_itself() {
        let s = two();
        assert_eq!(remap(&s, &s), vec![0, 1]);
        assert!(same_layout(&s, &s));
    }

    #[test]
    fn follows_the_physical_monitor_when_display_numbers_and_order_change() {
        let s = two();
        // Enumerated in the other order, DISPLAY numbers swapped, and the Dell is now primary.
        let c = vec![mon(r"\\.\DISPLAY1", "DELL#2", 0, 0, 1920, 1080, true), mon(r"\\.\DISPLAY2", "LG#1", -2560, 0, 2560, 1440, false)];
        assert_eq!(remap(&s, &c), vec![1, 0]);
        assert!(same_layout(&s, &c));
    }

    #[test]
    fn missing_second_monitor_falls_back_to_the_remaining_one() {
        let s = two();
        let c = vec![mon(r"\\.\DISPLAY1", "LG#1", 0, 0, 2560, 1440, true)];
        assert_eq!(remap(&s, &c), vec![0, 0]);
        assert!(!same_layout(&s, &c));
    }

    #[test]
    fn missing_primary_moves_its_windows_to_what_is_left() {
        let s = two();
        let c = vec![mon(r"\\.\DISPLAY2", "DELL#2", 0, 0, 1920, 1080, true)];
        assert_eq!(remap(&s, &c), vec![0, 0]);
    }

    #[test]
    fn replaced_monitor_takes_the_same_place_in_the_order() {
        let s = two();
        let c = vec![mon(r"\\.\DISPLAY1", "LG#1", 0, 0, 2560, 1440, true), mon(r"\\.\DISPLAY3", "SAMSUNG#9", 2560, 0, 3840, 2160, false)];
        assert_eq!(remap(&s, &c), vec![0, 1]);
    }

    #[test]
    fn resolution_change_keeps_the_monitor() {
        let s = two();
        let c = vec![mon(r"\\.\DISPLAY1", "LG#1", 0, 0, 1920, 1080, true), mon(r"\\.\DISPLAY2", "DELL#2", 1920, 0, 1920, 1080, false)];
        assert_eq!(remap(&s, &c), vec![0, 1]);
    }

    #[test]
    fn three_saved_on_two_uses_the_nearest_for_the_extra_one() {
        let s = vec![
            mon("", "A", -1920, 0, 1920, 1080, false),
            mon("", "B", 0, 0, 2560, 1440, true),
            mon("", "C", 2560, 0, 1920, 1080, false),
        ];
        // C is gone; A and B remain.
        let c = vec![mon("", "B", 0, 0, 2560, 1440, true), mon("", "A", -1920, 0, 1920, 1080, false)];
        let m = remap(&s, &c);
        assert_eq!(m[0], 1);
        assert_eq!(m[1], 0);
        assert_eq!(m[2], 0, "the right screen falls back to the screen nearest to the right");
    }

    #[test]
    fn without_device_info_uses_primary_then_position() {
        let s = vec![mon("", "", 0, 0, 1920, 1080, true), mon("", "", 1920, 0, 1920, 1080, false)];
        let c = vec![mon(r"\\.\DISPLAY5", "X", -1920, 0, 1920, 1080, false), mon(r"\\.\DISPLAY6", "Y", 0, 0, 1920, 1080, true)];
        assert_eq!(remap(&s, &c), vec![1, 0]);
    }

    #[test]
    fn empty_current_does_not_panic() {
        assert_eq!(remap(&two(), &[]), vec![0, 0]);
    }
}
