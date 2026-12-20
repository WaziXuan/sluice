//! The Sluice logo: a raised gate between two posts, water running out below it. Drawn
//! from primitives, for every place that shows it: windows, tray, programs, extension.

#[derive(Clone, Copy)]
enum Shape {
    /// x, y, w, h, corner radius
    Round(f32, f32, f32, f32, f32),
    /// x1, y1, x2, y2, width, rounded ends
    Bar(f32, f32, f32, f32, f32),
}

use Shape::*;

struct Prim {
    shape: Shape,
    /// colour in light mode
    light: u32,
    /// colour in dark mode
    dark: u32,
}

const FULL: &[Prim] = &[
    Prim {
        shape: Round(4.0, 4.0, 56.0, 56.0, 14.0),
        light: 0x0F6256,
        dark: 0x63C7AD,
    },
    Prim {
        shape: Bar(18.0, 17.0, 18.0, 37.0, 5.0),
        light: 0xF4F8F6,
        dark: 0x0E241F,
    },
    Prim {
        shape: Bar(46.0, 17.0, 46.0, 37.0, 5.0),
        light: 0xF4F8F6,
        dark: 0x0E241F,
    },
    Prim {
        shape: Round(24.0, 15.0, 16.0, 15.0, 3.0),
        light: 0xF4F8F6,
        dark: 0x0E241F,
    },
    Prim {
        shape: Bar(26.0, 37.0, 38.0, 37.0, 5.0),
        light: 0x84E0C5,
        dark: 0x144B3F,
    },
    Prim {
        shape: Bar(18.0, 47.0, 46.0, 47.0, 5.0),
        light: 0x84E0C5,
        dark: 0x144B3F,
    },
];

const SMALL: &[Prim] = &[
    Prim {
        shape: Round(2.0, 2.0, 60.0, 60.0, 15.0),
        light: 0x0F6256,
        dark: 0x63C7AD,
    },
    Prim {
        shape: Bar(17.0, 17.0, 17.0, 36.0, 7.0),
        light: 0xF4F8F6,
        dark: 0x0E241F,
    },
    Prim {
        shape: Bar(47.0, 17.0, 47.0, 36.0, 7.0),
        light: 0xF4F8F6,
        dark: 0x0E241F,
    },
    Prim {
        shape: Round(25.0, 14.0, 14.0, 16.0, 3.0),
        light: 0xF4F8F6,
        dark: 0x0E241F,
    },
    Prim {
        shape: Bar(17.0, 47.0, 47.0, 47.0, 7.0),
        light: 0x84E0C5,
        dark: 0x144B3F,
    },
];

impl Shape {
    fn dist(&self, x: f32, y: f32) -> f32 {
        match *self {
            Round(rx, ry, w, h, r) => {
                let qx = (x - rx - w / 2.0).abs() - w / 2.0 + r;
                let qy = (y - ry - h / 2.0).abs() - h / 2.0 + r;
                qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
            }
            Bar(x1, y1, x2, y2, w) => {
                let (dx, dy) = (x2 - x1, y2 - y1);
                let k = (((x - x1) * dx + (y - y1) * dy) / (dx * dx + dy * dy).max(1e-6))
                    .clamp(0.0, 1.0);
                (x - x1 - k * dx).hypot(y - y1 - k * dy) - w / 2.0
            }
        }
    }
}

/// Straight-alpha RGBA, `size` x `size`. `small` picks the simplified drawing for 16–24 px.
pub fn render(size: usize, small: bool, dark: bool) -> Vec<u8> {
    let prims = if small { SMALL } else { FULL };
    let px = 64.0 / size as f32;
    let mut out = Vec::with_capacity(size * size * 4);
    for j in 0..size {
        for i in 0..size {
            let (x, y) = ((i as f32 + 0.5) * px, (j as f32 + 0.5) * px);
            // Premultiplied "over" accumulation.
            let (mut c, mut a) = ([0f32; 3], 0f32);
            for p in prims {
                let cov = (0.5 - p.shape.dist(x, y) / px).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let hex = if dark { p.dark } else { p.light };
                for (n, ch) in c.iter_mut().enumerate() {
                    let g = ((hex >> (16 - 8 * n)) & 255) as f32;
                    *ch = g * cov + *ch * (1.0 - cov);
                }
                a = cov + a * (1.0 - cov);
            }
            for ch in c {
                out.push(if a > 0.0 {
                    (ch / a).round().clamp(0.0, 255.0) as u8
                } else {
                    0
                });
            }
            out.push((a * 255.0).round() as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_opaque_plate_with_alpha_corners() {
        let rgba = render(32, false, false);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        // Centre is opaque.
        let c = (16 * 32 + 16) * 4;
        assert_eq!(rgba[c + 3], 255);
        // The very corner is outside the rounded plate.
        assert_eq!(rgba[3], 0);
        // The water in light mode is #84E0C5.
        assert!(rgba.chunks_exact(4).any(|p| p == [0x84, 0xE0, 0xC5, 255]));
    }

    #[test]
    fn dark_mode_uses_the_dark_accent() {
        let rgba = render(48, false, true);
        let has_accent = rgba
            .chunks_exact(4)
            .any(|p| p[3] == 255 && p[0] == 0x63 && p[1] == 0xC7 && p[2] == 0xAD);
        assert!(has_accent);
    }

    #[test]
    fn small_variant_renders() {
        let rgba = render(16, true, false);
        assert_eq!(rgba.len(), 16 * 16 * 4);
        assert!(rgba.chunks_exact(4).any(|p| p[3] == 255));
    }
}
