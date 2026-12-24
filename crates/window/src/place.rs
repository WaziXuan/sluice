//! Where windows open: the main one as it was left (`window.json`), the small ones in the
//! lower right corner of the screen the user is at, one above the other.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::model::Sort;

/// Left, top, right and bottom in the pixels of the whole desktop.
pub type Area = [i32; 4];

/// How the main window was left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Saved {
    /// Of the window while it is not maximized.
    pub area: Option<Area>,
    pub maximized: bool,
    pub sort: Sort,
    pub reverse: bool,
    pub categories: Option<bool>,
    pub details_closed: bool,
}

const SORTS: [(Sort, &str); 4] = [
    (Sort::Added, "added"),
    (Sort::Name, "name"),
    (Sort::Size, "size"),
    (Sort::Status, "status"),
];

impl Saved {
    fn from_json(v: &Value) -> Self {
        let yes = |name: &str| v[name].as_bool();
        let number = |i: usize| i32::try_from(v["area"][i].as_i64()?).ok();
        let sort = v["sort"].as_str();
        Saved {
            area: (|| Some([number(0)?, number(1)?, number(2)?, number(3)?]))(),
            maximized: yes("maximized").unwrap_or(false),
            sort: SORTS
                .iter()
                .find(|(_, name)| sort == Some(name))
                .map_or(Sort::default(), |(sort, _)| *sort),
            reverse: yes("reverse").unwrap_or(false),
            categories: yes("categories"),
            details_closed: yes("details_closed").unwrap_or(false),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "area": self.area,
            "maximized": self.maximized,
            "sort": SORTS.iter().find(|(s, _)| *s == self.sort).map(|(_, name)| name),
            "reverse": self.reverse,
            "categories": self.categories,
            "details_closed": self.details_closed,
        })
    }

    /// As it was left; as new when there is nothing or nothing readable.
    pub fn load() -> Self {
        let text = file().and_then(|f| std::fs::read(f).ok());
        let value = text.and_then(|t| serde_json::from_slice(&t).ok());
        Self::from_json(&value.unwrap_or_default())
    }

    /// Losing this is no harm, so nothing is said about it.
    pub fn save(&self) {
        let Some(file) = file() else { return };
        let new = file.with_extension("json.new");
        if std::fs::write(&new, self.to_json().to_string()).is_ok() {
            let _ = std::fs::rename(&new, &file);
        }
    }
}

/// The language chosen in the settings, for what is said before the service answers.
/// Empty, as in the settings, means that of Windows.
pub fn chosen_language() -> String {
    let text = home().and_then(|h| std::fs::read(h.join("settings.json")).ok());
    language_in(&text.unwrap_or_default())
}

fn language_in(settings: &[u8]) -> String {
    let value: Value = serde_json::from_slice(settings).unwrap_or_default();
    let chosen = value["settings"]["language"].as_str();
    chosen.unwrap_or_default().into()
}

fn file() -> Option<PathBuf> {
    Some(home()?.join("window.json"))
}

/// Next to the files of the service; see docs/DESIGN.md 7.
fn home() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    let home = set("SLUICE_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(set("LOCALAPPDATA")?).join("Sluice")))?;
    home.is_dir().then_some(home)
}

/// Pixels two areas share, across and down.
fn shared(a: Area, b: Area) -> [i32; 2] {
    [0, 1].map(|i| (a[i + 2].min(b[i + 2]) - a[i].max(b[i])).max(0))
}

/// `area` when its title bar can be reached on one of the screens. Otherwise it is moved
/// into the screen it is mostly on; `None` when it is on none of them.
pub fn visible(area: Area, screens: &[Area]) -> Option<Area> {
    let title = [area[0], area[1], area[2], area[1].saturating_add(32)];
    let reachable = |s: &&Area| {
        let [across, down] = shared(title, **s);
        across >= 200 && down >= 24
    };
    if screens.iter().any(|s| reachable(&s)) {
        return Some(area);
    }
    let on = |s: &&Area| {
        let [across, down] = shared(area, **s);
        i64::from(across) * i64::from(down)
    };
    let screen = screens.iter().max_by_key(on).filter(|s| on(s) > 0)?;
    let mut fitted = area;
    for i in [0, 1] {
        let size = (area[i + 2] - area[i]).min(screen[i + 2] - screen[i]);
        fitted[i] = area[i].clamp(screen[i], screen[i + 2] - size);
        fitted[i + 2] = fitted[i] + size;
    }
    Some(fitted)
}

/// Whether two areas are at least `gap` apart, across or down.
fn apart(a: Area, b: Area, gap: i32) -> bool {
    a[2] + gap <= b[0] || b[2] + gap <= a[0] || a[3] + gap <= b[1] || b[3] + gap <= a[1]
}

/// What of `size` fits, and the margin that is left for it, across and down.
fn fitted(work: Area, size: [i32; 2], margin: i32) -> ([i32; 2], [i32; 2]) {
    let room = [work[2] - work[0], work[3] - work[1]];
    let size = [size[0].min(room[0]), size[1].min(room[1])];
    let edge = [0, 1].map(|i| margin.min((room[i] - size[i]) / 2));
    (size, edge)
}

/// The free place that is furthest right, and there the lowest one. If there is any free
/// place at all, there is one that ends at the margin or at the gap before another window,
/// both across and down (proofs/small.py), so only those are looked at.
fn free(work: Area, size: [i32; 2], taken: &[Area], margin: i32, gap: i32) -> Option<Area> {
    let ([w, h], edge) = fitted(work, size, margin);
    let ends = |i: usize| {
        let before = taken.iter().map(move |t| t[i] - gap);
        before.chain([work[i + 2] - edge[i]])
    };
    let mut best: Option<Area> = None;
    for right in ends(0) {
        for bottom in ends(1) {
            let spot = [right - w, bottom - h, right, bottom];
            // The margin is for looks; on the far sides room counts more.
            let inside = spot[0] >= work[0]
                && spot[1] >= work[1]
                && spot[2] <= work[2] - edge[0]
                && spot[3] <= work[3] - edge[1];
            let better = best.is_none_or(|b| (spot[2], spot[3]) > (b[2], b[3]));
            if inside && better && taken.iter().all(|t| apart(spot, *t, gap)) {
                best = Some(spot);
            }
        }
    }
    best
}

/// Where a small window of this size goes on `work`, the screen without the taskbar: the
/// lower right corner, above those that are there already, then beside them. When there is
/// no room left, each lies a step further up and left, so that none is quite covered.
pub fn corner(work: Area, size: [i32; 2], taken: &[Area], margin: i32, gap: i32) -> Area {
    if let Some(spot) = free(work, size, taken, margin, gap) {
        return spot;
    }
    let ([w, h], edge) = fitted(work, size, margin);
    let step = 2 * gap.max(1);
    let at = |n: i32| {
        let left = (work[2] - edge[0] - w - n * step).max(work[0]);
        let top = (work[3] - edge[1] - h - n * step).max(work[1]);
        [left, top, left + w, top + h]
    };
    let covers = |n: &i32| taken.iter().any(|t| t[2..] == at(*n)[2..]);
    at((0..=taken.len() as i32).find(|n| !covers(n)).unwrap_or(0))
}

/// Where a window goes that was at `before` and has another size now: its lower right
/// corner stays, and with it the buttons, unless that would put its title off the screen.
pub fn resized(work: Area, before: Area, size: [i32; 2]) -> Area {
    let (size, _) = fitted(work, size, 0);
    let mut area = before;
    for i in [0, 1] {
        area[i] = (before[i + 2] - size[i]).clamp(work[i], work[i + 2] - size[i]);
        area[i + 2] = area[i] + size[i];
    }
    area
}

/// The same for one that has only just opened: nobody uses it yet, so it may still go to
/// where it covers no other.
pub fn settled(
    work: Area,
    before: Area,
    size: [i32; 2],
    others: &[Area],
    margin: i32,
    gap: i32,
) -> Area {
    let stays = resized(work, before, size);
    if others.iter().all(|t| apart(stays, *t, gap)) {
        return stays;
    }
    free(work, size, others, margin, gap).unwrap_or(stays)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: Area = [0, 0, 1920, 1040];
    const RIGHT: Area = [1920, 0, 4480, 1400];

    #[test]
    fn a_window_never_opens_where_it_cannot_be_reached() {
        let both = [LEFT, RIGHT];
        let there = [2500, 100, 3900, 1000];
        assert_eq!(visible(there, &both), Some(there));
        // The second screen is gone.
        assert_eq!(visible(there, &[LEFT]), None);
        // Partly over the edge is how it was left, as long as it can be moved.
        let over = [1500, 100, 2900, 1000];
        assert_eq!(visible(over, &[LEFT]), Some(over));
        let sliver = [1800, 100, 3200, 1000];
        assert_eq!(visible(sliver, &[LEFT]), Some([520, 100, 1920, 1000]));
        let above = [100, -200, 1500, 700];
        assert_eq!(visible(above, &[LEFT]), Some([100, 0, 1500, 900]));
        let huge = [-900, -900, 9000, 9000];
        assert_eq!(visible(huge, &[LEFT]), Some(LEFT));
    }

    #[test]
    fn small_windows_do_not_cover_each_other() {
        let size = [460, 300];
        let mut taken: Vec<Area> = Vec::new();
        for _ in 0..12 {
            let spot = corner(LEFT, size, &taken, 24, 12);
            for other in &taken {
                assert!(shared(*other, spot).contains(&0), "{spot:?} {taken:?}");
            }
            assert!(spot[0] >= 0 && spot[1] >= 0);
            taken.push(spot);
        }
        assert_eq!(taken[0], [1436, 716, 1896, 1016]);
        assert_eq!(taken[1], [1436, 404, 1896, 704]);
        assert_eq!(taken[3], [964, 716, 1424, 1016]);
        // Full: a step off the corner, so that the one there can still be seen, and so on.
        let next = corner(LEFT, size, &taken, 24, 12);
        assert_eq!(next, [1412, 692, 1872, 992]);
        let more = [taken.clone(), vec![next]].concat();
        assert_eq!(corner(LEFT, size, &more, 24, 12), [1388, 668, 1848, 968]);
        // And on the other screen there is all the room.
        let other = corner(RIGHT, size, &taken, 24, 12);
        assert_eq!(other, [3996, 1076, 4456, 1376]);
    }

    /// Small screens where every place can be tried; proofs/small.py has the large ones.
    #[test]
    fn a_free_place_is_found_whenever_there_is_one() {
        let mut seed = 7u32;
        let mut any = |below: i32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as i32 % below
        };
        let (mut found, mut full) = (0, 0);
        for _ in 0..3000 {
            let work = [any(9) - 4, any(9) - 4, 24, 20];
            let size = [3 + any(8), 2 + any(8)];
            let (margin, gap) = (any(3), any(3));
            let taken: Vec<Area> = (0..any(14))
                .map(|_| {
                    let (x, y) = (any(24) - 3, any(20) - 3);
                    [x, y, x + 2 + any(9), y + 2 + any(9)]
                })
                .collect();
            let there = |x: i32, y: i32| {
                let spot = [x, y, x + size[0], y + size[1]];
                taken.iter().all(|t| apart(spot, *t, gap))
            };
            let room = (work[0]..=work[2] - margin - size[0])
                .any(|x| (work[1]..=work[3] - margin - size[1]).any(|y| there(x, y)));
            let spot = corner(work, size, &taken, margin, gap);
            assert_eq!(there(spot[0], spot[1]), room, "{work:?} {size:?} {taken:?}");
            assert!(spot[0] >= work[0] && spot[1] >= work[1], "{spot:?}");
            assert!(spot[2] <= work[2] && spot[3] <= work[3], "{spot:?}");
            (found, full) = (found + i32::from(room), full + i32::from(!room));
        }
        assert!(found > 300 && full > 300, "{found} {full}");
    }

    #[test]
    fn a_window_that_grows_keeps_its_buttons_in_place_and_its_title_on_the_screen() {
        let before = [1436, 716, 1896, 1016];
        assert_eq!(resized(LEFT, before, [520, 340]), [1376, 676, 1896, 1016]);
        // Moved to the top by the user, or larger than the screen.
        let above = [100, 0, 560, 184];
        assert_eq!(resized(LEFT, above, [460, 260]), [100, 0, 560, 260]);
        assert_eq!(resized(LEFT, before, [2000, 2000]), LEFT);
        // Just opened below another: that one is not covered.
        let other = [1436, 500, 1896, 704];
        let spot = settled(LEFT, before, [460, 340], &[other], 24, 12);
        assert_eq!(spot, [1436, 148, 1896, 488]);
    }

    #[test]
    fn the_chosen_language_is_read_from_the_settings_file() {
        let file = br#"{"version": 1, "settings": {"language": "en", "connections": 8}}"#;
        assert_eq!(language_in(file), "en");
        assert_eq!(language_in(b"{\"version\": 1}"), "");
        assert_eq!(language_in(b"broken"), "");
    }

    #[test]
    fn what_is_saved_comes_back_and_nonsense_is_ignored() {
        let saved = Saved {
            area: Some([-1200, 40, -80, 780]),
            maximized: true,
            sort: Sort::Size,
            reverse: true,
            categories: Some(false),
            details_closed: true,
        };
        assert_eq!(Saved::from_json(&saved.to_json()), saved);
        for odd in [json!(null), json!([1]), json!({"area": [1, 2], "sort": 3})] {
            assert_eq!(Saved::from_json(&odd), Saved::default());
        }
    }
}
