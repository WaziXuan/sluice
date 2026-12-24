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

/// Where a small window of this size goes on `screen`: the lower right corner, above
/// those that are there already, then beside them.
pub fn corner(screen: Area, size: [i32; 2], taken: &[Area], margin: i32, gap: i32) -> Area {
    let [w, h] = size;
    let at = |right: i32, bottom: i32| [right - w, bottom - h, right, bottom];
    let first = at(screen[2] - margin, screen[3] - margin);
    let mut spot = first;
    loop {
        let near = |t: &&Area| {
            let wide = [
                t[0] - gap + 1,
                t[1] - gap + 1,
                t[2] + gap - 1,
                t[3] + gap - 1,
            ];
            shared(wide, spot).iter().all(|n| *n > 0)
        };
        let Some(other) = taken.iter().find(near) else {
            return spot;
        };
        spot = at(spot[2], other[1] - gap);
        if spot[1] < screen[1] {
            spot = at(spot[0] - gap, first[3]);
        }
        if spot[0] < screen[0] {
            // The screen is full of them.
            return first;
        }
    }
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
        // Full: back to the corner. And on the other screen there is all the room.
        assert_eq!(corner(LEFT, size, &taken, 24, 12), taken[0]);
        let other = corner(RIGHT, size, &taken, 24, 12);
        assert_eq!(other, [3996, 1076, 4456, 1376]);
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
