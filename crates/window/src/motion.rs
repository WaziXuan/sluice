//! How things move, after WinUI: a pushed item sinks and springs back, the selection bar
//! travels to the chosen page, buttons fade. Everything stops asking for frames once it
//! has arrived, and nothing moves when Windows' animation effects are off.

use eframe::egui::{self, Color32, Id, Response, Stroke, Ui, emath::TSTransform, vec2};

use crate::theme::{
    I_ACTIVE, I_BELL, I_CHEVRON_DOWN, I_CHEVRON_UP, I_DELETE, I_FAILED, I_LINK, I_OPEN, I_PLAY,
    I_REFRESH, I_SET_DOWNLOADS, I_SETTINGS, I_WARN,
};

#[cfg(test)]
thread_local! {
    static MOTION_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_motion<R>(enabled: bool, f: impl FnOnce() -> R) -> R {
    MOTION_OVERRIDE.with(|cell| {
        let prev = cell.replace(Some(enabled));
        let out = f();
        cell.set(prev);
        out
    })
}

/// Windows' "Animation effects" setting.
pub fn on() -> bool {
    #[cfg(test)]
    if let Some(enabled) = MOTION_OVERRIDE.with(|cell| cell.get()) {
        return enabled;
    }
    crate::win::animations_on()
}

/// Seconds for a movement, or none at all.
pub fn secs(normal: f32) -> f32 {
    if on() { normal } else { 0.0 }
}

/// A box that follows the pointer, and fades where it was once it is let go.
pub fn fading(ctx: &egui::Context, id: Id, now: Option<egui::Rect>) -> Option<(egui::Rect, f32)> {
    if let Some(rect) = now {
        ctx.data_mut(|d| d.insert_temp(id, rect));
    }
    let time = if now.is_some() { 0.0 } else { secs(0.12) };
    let shown = ctx.animate_bool_with_time(id, now.is_some(), time);
    let rect = ctx.data(|d| d.get_temp(id))?;
    (shown > 0.0).then_some((rect, shown))
}

/// A CSS-style cubic-bezier(x1, y1, x2, y2).
fn bezier(p: [f32; 4], x: f32) -> f32 {
    let at = |a: f32, b: f32, t: f32| {
        3.0 * (1.0 - t) * (1.0 - t) * t * a + 3.0 * (1.0 - t) * t * t * b + t * t * t
    };
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..16 {
        let t = (lo + hi) / 2.0;
        if at(p[0], p[2], t) < x {
            lo = t;
        } else {
            hi = t;
        }
    }
    at(p[1], p[3], (lo + hi) / 2.0)
}

#[derive(Clone, Copy, Default)]
struct Sink {
    x: f32,
    v: f32,
    last: f64,
    moving: bool,
}

impl Sink {
    /// Moves on by `dt` seconds. Quick and firm going down; loose coming up, so it goes
    /// a little past its place before it rests.
    fn step(&mut self, held: bool, mut dt: f32) {
        let (to, stiffness, damping) = if held {
            (1.0, 1600.0, 75.0)
        } else {
            (0.0, 700.0, 26.0)
        };
        while dt > 0.0 {
            let h = dt.min(0.002);
            self.v += ((to - self.x) * stiffness - self.v * damping) * h;
            self.x += self.v * h;
            dt -= h;
        }
        self.moving = (self.x - to).abs() >= 0.004 || self.v.abs() >= 0.05;
        if !self.moving {
            (self.x, self.v) = (to, 0.0);
        }
    }
}

/// Whether something looks pushed. A quick click, or Space and Enter, are held long
/// enough to be seen.
pub fn pushed(ctx: &egui::Context, resp: &Response) -> bool {
    let (id, now) = (resp.id.with("pushed"), ctx.input(|i| i.time));
    let down = resp.is_pointer_button_down_on();
    let since = ctx.data(|d| d.get_temp::<f64>(id));
    if !on() {
        return down;
    }
    let by_key = resp.clicked() && !ctx.input(|i| i.pointer.any_released());
    if (down && since.is_none()) || by_key {
        ctx.data_mut(|d| d.insert_temp(id, now));
        return true;
    }
    let left = since.map_or(0.0, |at| at + HOLD - now);
    if !down && left <= 0.0 {
        if since.is_some() {
            ctx.data_mut(|d| d.remove::<f64>(id));
        }
        return false;
    }
    if !down {
        crate::app::wake(ctx, left);
    }
    true
}

/// Seconds that a push is to be seen at least.
const HOLD: f64 = 0.09;

/// How far something is pushed down, 0 to 1.
fn sink(ctx: &egui::Context, resp: &Response) -> f32 {
    let (id, now) = (resp.id.with("sink"), ctx.input(|i| i.time));
    let mut s = ctx.data(|d| d.get_temp::<Sink>(id)).unwrap_or_default();
    let held = pushed(ctx, resp);
    if (!held && s.x == 0.0 && s.v == 0.0) || !on() {
        return 0.0;
    }
    if !s.moving {
        // At rest no time passes.
        s.last = now;
    }
    let dt = ((now - s.last) as f32).clamp(0.0, 0.05);
    s.step(held, dt);
    s.last = now;
    if s.moving {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(id, s));
    s.x
}

const ICON_HOVER_SECS: f32 = 0.20;

#[derive(Clone, Copy, Default)]
struct IconHover {
    was_hovered: bool,
    start: Option<f64>,
    seen: u64,
}

fn icon_char(shape: &egui::Shape) -> Option<char> {
    let egui::Shape::Text(t) = shape else {
        return None;
    };
    let mut chars = t.galley.text().chars();
    let c = chars.next()?;
    (chars.next().is_none() && ('\u{E000}'..='\u{E029}').contains(&c)).then_some(c)
}

/// Returns `(scale, offset, angle)` for normalized progress `t` in `[0.0, 1.0)`.
fn icon_hover_pose(code: char, t: f32) -> (f32, egui::Vec2, f32) {
    let ease_out = 1.0 - (1.0 - t).powi(2);
    let pulse = (std::f32::consts::PI * ease_out).sin();
    match code {
        // Smooth damped turn peaking around +32° (~0.56 rad) and settling back to 0°.
        I_SETTINGS | I_REFRESH => {
            let angle = 0.66 * (std::f32::consts::PI * t).sin() * (1.0 - t * 0.3);
            (1.0, egui::Vec2::ZERO, angle)
        }
        // Damped pendulum swing with a subtle lift.
        I_BELL | I_WARN | I_FAILED | I_DELETE => {
            let angle = 0.20 * (1.0 - t).powi(2) * (t * std::f32::consts::TAU * 1.5).sin();
            (1.0, vec2(0.0, -0.8 * pulse), angle)
        }
        // Directional nudge / bob.
        I_ACTIVE | I_SET_DOWNLOADS | I_CHEVRON_DOWN => (1.0, vec2(0.0, 2.2 * pulse), 0.0),
        I_CHEVRON_UP => (1.0, vec2(0.0, -2.2 * pulse), 0.0),
        I_PLAY => (1.0, vec2(1.8 * pulse, 0.0), 0.0),
        I_OPEN => (1.0, vec2(1.5 * pulse, -1.5 * pulse), 0.0),
        I_LINK => (1.0, vec2(1.4 * pulse, -0.8 * pulse), 0.0),
        // Default pop & lift for all other Sluice icon glyphs.
        _ => (1.0 + 0.16 * pulse, vec2(0.0, -1.3 * pulse), 0.0),
    }
}

/// One-shot semantic hover motion for Sluice icon `TextShape`s in `[from, to)`.
/// Fires only on a fresh rising edge of `hovered`, never on first appearance under the cursor,
/// and requests zero repaints once settled or when Windows animation effects are off.
pub fn animate_icons(
    ctx: &egui::Context,
    layer: egui::LayerId,
    id: Id,
    hovered: bool,
    from: egui::layers::ShapeIdx,
    to: egui::layers::ShapeIdx,
) {
    if from.0 >= to.0 {
        return;
    }
    let key = id.with("ico-hover");
    if !on() {
        if ctx.data(|d| d.get_temp::<IconHover>(key)).is_some() {
            ctx.data_mut(|d| d.remove::<IconHover>(key));
        }
        return;
    }
    let has_icon = ctx.graphics(|g| {
        g.get(layer).is_some_and(|list| {
            list.all_entries()
                .skip(from.0)
                .take(to.0 - from.0)
                .any(|s| icon_char(&s.shape).is_some())
        })
    });
    if !has_icon {
        return;
    }
    let (now, pass) = (ctx.input(|i| i.time), ctx.cumulative_pass_nr());
    let (mut st, fresh) = match ctx.data(|d| d.get_temp::<IconHover>(key)) {
        Some(prev) => (prev, pass.saturating_sub(prev.seen) > 3),
        None => (IconHover::default(), true),
    };
    if !fresh && hovered && !st.was_hovered {
        st.start = Some(now);
    }
    st.was_hovered = hovered;
    st.seen = pass;
    let dur = secs(ICON_HOVER_SECS);
    let Some(start) = st.start else {
        ctx.data_mut(|d| d.insert_temp(key, st));
        return;
    };
    let t = if dur > 0.0 {
        ((now - start) / f64::from(dur)).max(0.0) as f32
    } else {
        1.0
    };
    if t >= 1.0 {
        st.start = None;
        ctx.data_mut(|d| d.insert_temp(key, st));
        return;
    }
    ctx.data_mut(|d| d.insert_temp(key, st));
    ctx.request_repaint();
    if t <= 0.0 {
        return;
    }
    ctx.graphics_mut(|g| {
        let list = g.entry(layer);
        for i in from.0..to.0 {
            list.mutate_shape(egui::layers::ShapeIdx(i), |s| {
                let Some(code) = icon_char(&s.shape) else {
                    return;
                };
                let (scale, offset, angle) = icon_hover_pose(code, t);
                if (scale - 1.0).abs() <= 1e-4 && offset == egui::Vec2::ZERO && angle.abs() <= 1e-4
                {
                    return;
                }
                let center = match &s.shape {
                    egui::Shape::Text(t_shape) => t_shape.visual_bounding_rect().center(),
                    _ => return,
                };
                if (scale - 1.0).abs() > 1e-4 || offset != egui::Vec2::ZERO {
                    let how = TSTransform::new(center.to_vec2() * (1.0 - scale) + offset, scale);
                    s.shape.transform(how);
                }
                if angle.abs() > 1e-4
                    && let egui::Shape::Text(t_shape) = &mut s.shape
                {
                    let pivot = center + offset;
                    let d = pivot - t_shape.pos;
                    t_shape.pos = pivot - egui::emath::Rot2::from_angle(angle) * d;
                    t_shape.angle += angle;
                }
            });
        }
    });
}

/// How something answers being pushed: only what is an item of its own moves as a whole.
#[derive(Clone, Copy, PartialEq)]
pub enum Feel {
    /// Sidebar items: the whole item sinks.
    Tile,
    /// Buttons with a label stay where they are and fade a little.
    Button,
    /// Coloured buttons have no other fill for the pointer, so they fade under it too.
    Accent,
    /// The symbol gives way, its button stays.
    Icon,
    /// What opens a menu or a list: its arrow dips.
    Chevron,
}

/// Draws something that can be pushed: `paint` paints it and gives its response.
/// Also says how far it is down.
pub fn feel(ui: &mut Ui, kind: Feel, paint: impl FnOnce(&mut Ui) -> Response) -> (Response, f32) {
    let (ctx, layer) = (ui.ctx().clone(), ui.layer_id());
    let next = || ctx.graphics_mut(|g| g.entry(layer).next_idx());
    let from = next();
    // The outline and the brighter fill are for the keyboard's focus; under the mouse a
    // button gets quieter instead.
    let focus = ui.visuals().widgets.active;
    let mouse = ui.input(|i| i.pointer.any_down());
    if mouse {
        let w = &mut ui.visuals_mut().widgets;
        (w.active.bg_stroke, w.active.weak_bg_fill) = (Stroke::NONE, w.inactive.weak_bg_fill);
    }
    let r = paint(ui);
    if mouse {
        ui.visuals_mut().widgets.active = focus;
    }
    let to = next();
    animate_icons(&ctx, layer, r.id, r.hovered(), from, to);
    let down = if matches!(kind, Feel::Button | Feel::Accent) {
        0.0
    } else {
        sink(&ctx, &r)
    };
    let around =
        |c: egui::Pos2, s: f32, y: f32| TSTransform::new(c.to_vec2() * (1.0 - s) + vec2(0.0, y), s);
    if kind == Feel::Tile {
        if down != 0.0 {
            let how = around(r.rect.center(), 1.0 - 0.045 * down, down);
            ctx.graphics_mut(|g| g.entry(layer).transform_range(from, to, how));
        }
        return (r, down);
    }
    let fade = |name: &str, on: bool| ctx.animate_bool_with_time(r.id.with(name), on, secs(0.083));
    let mut dim = 0.24
        * fade(
            "dim",
            matches!(kind, Feel::Button | Feel::Accent) && pushed(&ctx, &r),
        );
    if kind == Feel::Accent {
        dim += 0.1 * fade("over", r.hovered());
    }
    if dim <= 0.0 && down == 0.0 {
        return (r, down);
    }
    ctx.graphics_mut(|g| {
        let list = g.entry(layer);
        for i in from.0..to.0 {
            list.mutate_shape(egui::layers::ShapeIdx(i), |s| {
                if down != 0.0
                    && let egui::Shape::Text(x) = &s.shape
                {
                    let arrow = x.galley.text().starts_with(I_CHEVRON_DOWN);
                    match kind {
                        Feel::Icon => {
                            s.shape
                                .transform(around(r.rect.center(), 1.0 - 0.16 * down, 0.0));
                        }
                        Feel::Chevron if arrow => {
                            s.shape
                                .transform(TSTransform::from_translation(vec2(0.0, 2.5 * down)));
                        }
                        _ => {}
                    }
                }
                if dim > 0.0 {
                    egui::epaint::shape_transform::adjust_colors(&mut s.shape, move |c| {
                        // Stands for "the text's own colour", which is faded by itself.
                        if *c != Color32::PLACEHOLDER {
                            *c = c.gamma_multiply(1.0 - dim);
                        }
                    });
                }
            });
        }
    });
    (r, down)
}

/// How much longer than at rest a stretching bar gets at most, in points. WinUI's own bar
/// reaches all the way from the old place to the new one, which is too long in a tall list.
const STRETCH: f32 = 24.0;

/// Two edges of something that moves to a new place.
#[derive(Clone, Copy)]
struct Glide {
    from: [f32; 2],
    to: [f32; 2],
    start: f64,
    secs: f32,
    seen: u64,
    what: Id,
}

impl Glide {
    /// The same thing in another place: the whole way moves along with it.
    fn shift(&mut self, what: Id, to: [f32; 2]) {
        if self.what == what {
            let by = [to[0] - self.to[0], to[1] - self.to[1]];
            self.from = [self.from[0] + by[0], self.from[1] + by[1]];
            self.to = to;
        }
    }

    /// Where the edges are after `k` (0 to 1) of the way. With `stretch` the edge in front
    /// takes a third of the time, then the one behind catches up (WinUI's own curves); on a
    /// long way both stay near their middle, so that the bar never spans the whole list.
    fn at(&self, k: f32, stretch: bool) -> [f32; 2] {
        if k >= 1.0 {
            return self.to;
        }
        let (front, back) = if stretch {
            let front = bezier([0.9, 0.1, 1.0, 0.2], (k * 3.0).min(1.0));
            let back = bezier([0.1, 0.9, 0.2, 1.0], ((k * 3.0 - 1.0) / 2.0).max(0.0));
            let way = [0, 1].map(|i| (self.to[i] - self.from[i]).abs());
            let part = (STRETCH / way[0].max(way[1]).max(STRETCH)).min(1.0);
            let (middle, half) = ((front + back) / 2.0, (front - back) / 2.0 * part);
            (middle + half, middle - half)
        } else {
            let ease = 1.0 - (1.0 - k).powi(3);
            (ease, ease)
        };
        let down = self.to[0] > self.from[0];
        let edges = if down { [back, front] } else { [front, back] };
        let [a, b] = [0, 1].map(|i| egui::lerp(self.from[i]..=self.to[i], edges[i]));
        // Sent elsewhere again and again while it is still long, it must not add up.
        let most = self.to[1] - self.to[0] + STRETCH;
        match stretch && b - a > most {
            true if down => [b - most, b],
            true => [a, a + most],
            false => [a, b],
        }
    }
}

/// Where the two edges are now, on their way to `to`.
pub fn glide(ctx: &egui::Context, id: Id, to: [f32; 2], time: f32, stretch: bool) -> [f32; 2] {
    glide_to(ctx, id, Id::new(to.map(f32::to_bits)), to, time, stretch)
}

/// The same, but only a change of `what` is a journey: when the layout moves the same
/// thing, the edges are there at once.
pub fn glide_to(
    ctx: &egui::Context,
    id: Id,
    what: Id,
    to: [f32; 2],
    time: f32,
    stretch: bool,
) -> [f32; 2] {
    let (now, pass) = (ctx.input(|i| i.time), ctx.cumulative_pass_nr());
    let part = |g: &Glide| {
        if g.secs > 0.0 {
            (((now - g.start) as f32) / g.secs).clamp(0.0, 1.0)
        } else {
            1.0
        }
    };
    let mut g = match ctx.data(|d| d.get_temp::<Glide>(id)) {
        // Not on screen a moment ago: it is simply there.
        Some(g) if pass.saturating_sub(g.seen) <= 4 => g,
        _ => Glide {
            from: to,
            to,
            start: now,
            secs: 0.0,
            seen: pass,
            what,
        },
    };
    g.shift(what, to);
    if g.to != to {
        g = Glide {
            from: g.at(part(&g), stretch),
            to,
            start: now,
            secs: secs(time),
            seen: pass,
            what,
        };
    }
    g.seen = pass;
    let k = part(&g);
    ctx.data_mut(|d| d.insert_temp(id, g));
    if k < 1.0 {
        ctx.request_repaint();
    }
    g.at(k, stretch)
}

/// How far something is open, 0 to 1, slowing down towards the end.
pub fn opening(ctx: &egui::Context, id: Id, open: bool) -> f32 {
    let t = ctx.animate_bool_with_time(id, open, secs(0.167));
    1.0 - (1.0 - t).powi(3)
}

#[derive(Clone, Copy)]
struct Entrance {
    start: f64,
    seen: u64,
}

/// Calm ease-out entrance for a modal dialog, 0 to 1, with no overshoot.
/// Starts over if the dialog was not shown for more than 3 passes; instant when
/// Windows animation effects are off.
pub fn modal_entrance(ctx: &egui::Context, id: Id) -> f32 {
    if !on() {
        return 1.0;
    }
    let (now, pass) = (ctx.input(|i| i.time), ctx.cumulative_pass_nr());
    let key = id.with("entrance");
    let mut e = match ctx.data(|d| d.get_temp::<Entrance>(key)) {
        Some(e) if pass.saturating_sub(e.seen) <= 3 => e,
        _ => Entrance {
            start: now,
            seen: pass,
        },
    };
    e.seen = pass;
    ctx.data_mut(|d| d.insert_temp(key, e));
    let dur = secs(0.11);
    if dur <= 0.0 {
        return 1.0;
    }
    let t = (((now - e.start) as f32) / dur).clamp(0.0, 1.0);
    if t < 1.0 {
        ctx.request_repaint();
    }
    1.0 - (1.0 - t).powi(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pushed_item_comes_back_and_rests() {
        let mut s = Sink::default();
        for _ in 0..40 {
            s.step(true, 0.01);
        }
        assert_eq!(s.x, 1.0);
        let mut lowest = 1.0f32;
        for _ in 0..100 {
            s.step(false, 0.01);
            lowest = lowest.min(s.x);
        }
        assert!(lowest < 0.0, "springs past its place");
        assert_eq!((s.x, s.moving), (0.0, false));
    }

    #[test]
    fn an_interrupted_journey_goes_on_from_where_it_is_and_ends_at_the_new_place() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let mut look = |page: &str, to: f32| {
            time += 0.02;
            let input = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let (mut at, mut other) = ([0.0; 2], [0.0; 2]);
            let _ = ctx.run_ui(input, |ui| {
                let what = Id::new(page);
                at = glide_to(ui.ctx(), Id::new("bar"), what, [to, to + 16.0], 0.5, true);
                // A second bar that never turns off on its way to "b".
                let b = page != "a";
                let to = if b { 200.0 } else { 0.0 };
                let id = Id::new("other");
                other = glide_to(ui.ctx(), id, Id::new(b), [to, to + 16.0], 0.5, true);
            });
            (at, other)
        };
        look("a", 0.0);
        for _ in 0..8 {
            look("b", 200.0);
        }
        let (turned, straight) = look("c", 50.0);
        let near = [0, 1].map(|i| (turned[i] - straight[i]).abs() < 0.1);
        assert!(near == [true; 2] || !on(), "{straight:?} {turned:?}");
        // The window gets higher under way: the journey moves with its end.
        look("c", 80.0);
        for _ in 0..30 {
            look("c", 80.0);
        }
        assert_eq!(look("c", 80.0).0, [80.0, 96.0]);
        assert_eq!(
            look("c", 120.0).0,
            [120.0, 136.0],
            "the same page is just there"
        );
    }

    #[test]
    fn a_quick_push_is_seen_and_then_lets_the_window_rest() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let mut look = |events: Vec<egui::Event>| {
            time += 0.02;
            let input = egui::RawInput {
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut down = false;
            let _ = ctx.run_ui(input, |ui| {
                let r = ui.allocate_response(vec2(99.0, 99.0), egui::Sense::click());
                down = pushed(ui.ctx(), &r);
            });
            down
        };
        let button = |pressed| egui::Event::PointerButton {
            pos: egui::pos2(50.0, 50.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        look(vec![egui::Event::PointerMoved(egui::pos2(50.0, 50.0))]);
        assert!(!look(vec![]));
        assert!(look(vec![button(true)]));
        assert!(
            look(vec![button(false)]) || !on(),
            "let go at once, still seen"
        );
        for _ in 0..6 {
            look(vec![]);
        }
        assert!(!look(vec![]));
    }

    #[test]
    fn the_bar_starts_and_ends_exactly_in_place() {
        let g = Glide {
            from: [10.0, 26.0],
            to: [110.0, 126.0],
            start: 0.0,
            secs: 0.5,
            seen: 0,
            what: Id::NULL,
        };
        for stretch in [true, false] {
            for (k, want) in [(0.0, g.from), (1.0, g.to)] {
                let got = g.at(k, stretch);
                assert!((got[0] - want[0]).abs() < 0.1 && (got[1] - want[1]).abs() < 0.1);
            }
        }
        // On its way it is longer than at rest.
        let [a, b] = g.at(0.35, true);
        assert!(b - a > 30.0);
    }

    #[test]
    fn the_bar_stays_short_and_never_turns_back_however_far_it_goes() {
        let most = 16.0 + STRETCH + 0.01;
        for way in [-900.0f32, -340.0, -34.0, 34.0, 340.0, 900.0] {
            let mut g = Glide {
                from: [1000.0, 1016.0],
                to: [1000.0 + way, 1016.0 + way],
                start: 0.0,
                secs: 0.5,
                seen: 0,
                what: Id::NULL,
            };
            let mut last = g.from;
            for i in 0..=500 {
                let [a, b] = g.at(i as f32 / 500.0, true);
                assert!(b - a > 15.9 && b - a < most, "{way} {i}: {a} {b}");
                let on = [a - last[0], b - last[1]].map(|d| d * way.signum());
                assert!(on[0] > -0.01 && on[1] > -0.01, "{way} {i}: goes back");
                last = [a, b];
            }
            // Sent on to another place while it is long, over and over.
            for i in 0..20 {
                g.from = g.at(0.33, true);
                let to = if i % 2 == 0 { 0.0 } else { 1000.0 + way };
                g.to = [to, to + 16.0];
                for k in 0..=100 {
                    let [a, b] = g.at(k as f32 / 100.0, true);
                    assert!(b - a < most, "{way} {i} {k}: {a} {b}");
                }
            }
        }
    }

    #[test]
    fn modal_entrance_eases_and_rests() {
        with_motion(true, || {
            let ctx = egui::Context::default();
            let id = Id::new("test-modal");
            let run = |time: f64, show: bool| {
                let input = egui::RawInput {
                    time: Some(time),
                    ..Default::default()
                };
                let mut k = 1.0;
                let out = ctx.run_ui(input, |ui| {
                    if show {
                        k = modal_entrance(ui.ctx(), id);
                    }
                });
                let repaint = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay
                    == std::time::Duration::ZERO;
                (k, repaint)
            };
            let (first, repaint) = run(0.0, true);
            assert_eq!(first, 0.0);
            assert!(repaint, "asks for repaint while entering");
            let (mid, mid_repaint) = run(0.055, true);
            assert!(mid > 0.5 && mid < 1.0, "cubic ease-out midpoint: {mid}");
            assert!(mid_repaint);
            let (done, _) = run(0.2, true);
            assert_eq!(done, 1.0);
            let (rest, rest_repaint) = run(0.22, true);
            assert_eq!(rest, 1.0);
            assert!(!rest_repaint, "stops requesting repaint at rest");
            // Absent for more than 3 passes: starts over.
            for t in [0.3, 0.4, 0.5, 0.6] {
                run(t, false);
            }
            let (again, again_repaint) = run(0.7, true);
            assert_eq!(again, 0.0);
            assert!(again_repaint);
        });

        with_motion(false, || {
            let ctx = egui::Context::default();
            let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
            let id = Id::new("test-modal-reduced");
            let input = egui::RawInput {
                time: Some(0.0),
                ..Default::default()
            };
            let mut k = 0.0;
            let out = ctx.run_ui(input, |ui| {
                k = modal_entrance(ui.ctx(), id);
            });
            let repaint = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay
                == std::time::Duration::ZERO;
            assert_eq!(k, 1.0, "instant when reduced motion is active");
            assert!(!repaint, "no animation repaint under reduced motion");
        });
    }

    #[test]
    fn icon_hover_animates_once_keeps_center_and_label_still_and_rests() {
        let icon_shapes = |out: &egui::FullOutput| -> Vec<(String, egui::Pos2, f32, egui::Rect)> {
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some((
                        t.galley.text().to_owned(),
                        t.pos,
                        t.angle,
                        t.visual_bounding_rect(),
                    )),
                    _ => None,
                })
                .collect()
        };
        let repainting = |out: &egui::FullOutput| {
            out.viewport_output[&egui::ViewportId::ROOT].repaint_delay == std::time::Duration::ZERO
        };

        // Rising edge, center-pivot rotation, adjacent text untouched, settle, no replay, re-entry.
        with_motion(true, || {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            let id = Id::new("hover-settings-test");
            let run = |time: f64, hovered: bool| {
                let input = egui::RawInput {
                    time: Some(time),
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| {
                    let layer = ui.layer_id();
                    let from = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
                    ui.painter().text(
                        egui::pos2(40.0, 40.0),
                        egui::Align2::CENTER_CENTER,
                        I_SETTINGS,
                        egui::FontId::new(18.0, crate::theme::icons()),
                        Color32::WHITE,
                    );
                    ui.painter().text(
                        egui::pos2(64.0, 40.0),
                        egui::Align2::LEFT_CENTER,
                        "Settings",
                        egui::FontId::new(13.0, egui::FontFamily::Proportional),
                        Color32::WHITE,
                    );
                    let to = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
                    animate_icons(ui.ctx(), layer, id, hovered, from, to);
                })
            };

            let _ = run(0.0, false);
            let base_out = run(0.02, false);
            assert!(
                !repainting(&base_out),
                "delay={:?} causes={:?}",
                base_out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
                ctx.repaint_causes()
            );
            let base = icon_shapes(&base_out);
            let (base_ico, base_lbl) = (&base[0], &base[1]);

            // Rising edge at t=0.04: requests repaint, shape still unmutated at t==0.
            let edge_out = run(0.04, true);
            assert!(repainting(&edge_out));
            let edge = icon_shapes(&edge_out);
            assert_eq!(edge[0].1, base_ico.1);
            assert_eq!(edge[0].2, 0.0);

            // Mid-animation at t=0.12 (elapsed=0.08s of 0.20s): rotated around visual center, label still.
            let mid_out = run(0.12, true);
            assert!(repainting(&mid_out));
            let mid = icon_shapes(&mid_out);
            let (mid_ico, mid_lbl) = (&mid[0], &mid[1]);
            assert!(mid_ico.2 > 0.3 && mid_ico.2 < 0.65, "angle={}", mid_ico.2);
            let center_err = (mid_ico.3.center() - base_ico.3.center()).length();
            assert!(center_err < 1e-2, "center drifted by {center_err}");
            assert_eq!(mid_lbl.1, base_lbl.1, "label pos must stay unchanged");
            assert_eq!(mid_lbl.2, 0.0, "label angle must stay unchanged");

            // After 0.25s while still hovered: returns to exact rest immediately, and stops
            // requesting repaints once egui's trailing `outstanding` repaint drains.
            let settled_out = run(0.29, true);
            let settled = icon_shapes(&settled_out);
            assert_eq!(settled[0].1, base_ico.1);
            assert_eq!(settled[0].2, 0.0);
            assert_eq!(settled[0].3, base_ico.3);

            // Next pass still hovered: zero repaints, does not replay.
            let rest_out = run(0.33, true);
            assert!(!repainting(&rest_out));
            assert_eq!(icon_shapes(&rest_out)[0].2, 0.0);
            let still_out = run(0.37, true);
            assert!(!repainting(&still_out));
            assert_eq!(icon_shapes(&still_out)[0].2, 0.0);

            // Leave and re-enter: replays.
            let _ = run(0.42, false);
            let re_edge = run(0.46, true);
            assert!(repainting(&re_edge));
            let re_mid = run(0.54, true);
            assert!(repainting(&re_mid));
            assert!(icon_shapes(&re_mid)[0].2 > 0.3);
        });

        // First appearance already under cursor must not fire.
        with_motion(true, || {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            let id = Id::new("hover-appear-test");
            let run = |time: f64, show: bool| {
                ctx.run_ui(
                    egui::RawInput {
                        time: Some(time),
                        ..Default::default()
                    },
                    |ui| {
                        if show {
                            let layer = ui.layer_id();
                            let from = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
                            ui.painter().text(
                                egui::pos2(30.0, 30.0),
                                egui::Align2::CENTER_CENTER,
                                I_REFRESH,
                                egui::FontId::new(18.0, crate::theme::icons()),
                                Color32::WHITE,
                            );
                            let to = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
                            animate_icons(ui.ctx(), layer, id, true, from, to);
                        }
                    },
                )
            };
            // Warm up pass 0 while absent so egui's initial `outstanding: 1` drains first.
            let _ = run(0.0, false);
            let first = run(0.02, true);
            assert!(!repainting(&first));
            let next = run(0.08, true);
            assert!(!repainting(&next));
            assert_eq!(icon_shapes(&next)[0].2, 0.0);
            // Hidden for >3 passes, then reappears under cursor: still must not fire.
            for t in [0.12, 0.16, 0.20, 0.24] {
                let _ = run(t, false);
            }
            let back = run(0.28, true);
            assert!(!repainting(&back));
            assert_eq!(icon_shapes(&back)[0].2, 0.0);
        });

        // Verify semantic choreography directions across icon groups.
        let (_, _, turn_a) = icon_hover_pose(I_SETTINGS, 0.45);
        let (_, _, turn_r) = icon_hover_pose(I_REFRESH, 0.45);
        assert!(turn_a > 0.5 && turn_a < 0.62 && turn_a == turn_r);
        let (_, bell_off, bell_a) = icon_hover_pose(I_BELL, 0.16);
        assert!(bell_off.y < 0.0 && bell_a > 0.05);
        let (_, warn_off, warn_a) = icon_hover_pose(I_WARN, 0.50);
        assert!(warn_off.y < 0.0 && warn_a < 0.0);
        assert!(icon_hover_pose(I_FAILED, 0.2).2.abs() > 0.0);
        assert!(icon_hover_pose(I_DELETE, 0.2).2.abs() > 0.0);
        assert!(icon_hover_pose(I_SET_DOWNLOADS, 0.3).1.y > 1.0);
        assert!(icon_hover_pose(I_ACTIVE, 0.3).1.y > 1.0);
        assert!(icon_hover_pose(I_CHEVRON_DOWN, 0.3).1.y > 1.0);
        assert!(icon_hover_pose(I_CHEVRON_UP, 0.3).1.y < -1.0);
        assert!(icon_hover_pose(I_PLAY, 0.3).1.x > 1.0);
        let (_, open_off, _) = icon_hover_pose(I_OPEN, 0.3);
        assert!(open_off.x > 1.0 && open_off.y < -1.0);
        let (_, link_off, _) = icon_hover_pose(I_LINK, 0.3);
        assert!(link_off.x > 1.0 && link_off.y < -0.5);
        let (pop_s, pop_off, pop_a) = icon_hover_pose(crate::theme::I_FOLDER, 0.3);
        assert!(pop_s > 1.1 && pop_off.y < -0.5 && pop_a == 0.0);

        // Under reduced motion: zero transforms and zero repaints.
        with_motion(false, || {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            let id = Id::new("hover-reduced-test");
            let run = |time: f64, hovered: bool| {
                ctx.run_ui(
                    egui::RawInput {
                        time: Some(time),
                        ..Default::default()
                    },
                    |ui| {
                        let layer = ui.layer_id();
                        let from = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
                        ui.painter().text(
                            egui::pos2(30.0, 30.0),
                            egui::Align2::CENTER_CENTER,
                            I_SETTINGS,
                            egui::FontId::new(18.0, crate::theme::icons()),
                            Color32::WHITE,
                        );
                        let to = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
                        animate_icons(ui.ctx(), layer, id, hovered, from, to);
                    },
                )
            };
            let base = icon_shapes(&run(0.0, false));
            let _ = run(0.02, true);
            let out = run(0.10, true);
            assert!(!repainting(&out));
            let after = icon_shapes(&out);
            assert_eq!(after[0].1, base[0].1);
            assert_eq!(after[0].2, 0.0);
            assert_eq!(after[0].3, base[0].3);
        });
    }
}
