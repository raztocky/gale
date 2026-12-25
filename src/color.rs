//! CSS colour functions: `rgb()`, `hsl()`, `hwb()`, `lab()`, `lch()`,
//! `oklab()`, `oklch()` and `color-mix()`, worked out to the 8-bit sRGB
//! colours Brickle draws with. Colours a screen can't show are clipped.

use crate::css::{self, Color};
use crate::gradient::split_top;

/// Longest colour followed, and deepest nesting of `color-mix()`.
const MAX_TEXT: usize = 4096;
const MAX_DEPTH: usize = 8;

/// sRGB, 0..=1 when a screen can show it, and alpha.
type Rgba = ([f64; 3], f64);

/// How colours are mixed: in which space and, if that has hues, which way
/// around the colour wheel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Method {
    space: Space,
    way: Way,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Way {
    Shorter,
    Longer,
    Increasing,
    Decreasing,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Space {
    Srgb,
    SrgbLinear,
    Hsl,
    Hwb,
    Lab,
    Lch,
    Oklab,
    Oklch,
}

/// Does `text` (lowercased) start with the name of a colour function? True
/// for those Brickle can't work out too: a declaration using one is invalid.
pub fn is_function(text: &str) -> bool {
    let Some((name, _)) = text.split_once('(') else {
        return false;
    };
    matches!(name, "rgb" | "rgba" | "color-mix" | "color") || space(name).is_some()
}

/// The space a colour function other than `rgb()` is named after.
fn space(name: &str) -> Option<Space> {
    Some(match name {
        "hsl" | "hsla" => Space::Hsl,
        "hwb" => Space::Hwb,
        "lab" => Space::Lab,
        "lch" => Space::Lch,
        "oklab" => Space::Oklab,
        "oklch" => Space::Oklch,
        _ => return None,
    })
}

/// The colour a function (as written, lowercased) stands for. `current` is
/// the text colour, for `currentcolor`, if it's known yet.
pub fn parse(text: &str, current: Option<Color>) -> Option<Color> {
    if text.len() > MAX_TEXT {
        return None;
    }
    let (rgb, a) = function(text, current, 0)?;
    let byte = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    Some(Color {
        r: byte(rgb[0]),
        g: byte(rgb[1]),
        b: byte(rgb[2]),
        a: byte(a),
    })
}

fn function(text: &str, current: Option<Color>, depth: usize) -> Option<Rgba> {
    let (name, args) = text.split_once('(')?;
    // Whatever is still open when a sheet or attribute ends is closed.
    let args = args.strip_suffix(')').unwrap_or(args);
    if name == "color-mix" {
        return mix(args, current, depth);
    }
    // Commas and slashes are treated like spaces: `var()` drops slashes.
    let parts: Vec<&str> = split_args(args);
    let (c, alpha) = match parts[..] {
        [a, b, c] => ([a, b, c], None),
        [a, b, c, alpha] => ([a, b, c], Some(alpha)),
        _ => return None,
    };
    let alpha = match alpha {
        Some(a) => scaled(a, 1.0)?.clamp(0.0, 1.0),
        None => 1.0,
    };
    if matches!(name, "rgb" | "rgba") {
        let ch = |s| Some(scaled(s, 255.0)?.clamp(0.0, 255.0) / 255.0);
        return Some(([ch(c[0])?, ch(c[1])?, ch(c[2])?], alpha));
    }
    let space = space(name)?;
    let v = match space {
        Space::Hsl | Space::Hwb => {
            let pct = |s| Some(scaled(s, 100.0)?.clamp(0.0, 100.0) / 100.0);
            [hue(c[0])?, pct(c[1])?, pct(c[2])?]
        }
        Space::Lab => [
            scaled(c[0], 100.0)?.clamp(0.0, 100.0),
            scaled(c[1], 125.0)?,
            scaled(c[2], 125.0)?,
        ],
        Space::Lch => [
            scaled(c[0], 100.0)?.clamp(0.0, 100.0),
            scaled(c[1], 150.0)?.max(0.0),
            hue(c[2])?,
        ],
        Space::Oklab => [
            scaled(c[0], 1.0)?.clamp(0.0, 1.0),
            scaled(c[1], 0.4)?,
            scaled(c[2], 0.4)?,
        ],
        Space::Oklch => [
            scaled(c[0], 1.0)?.clamp(0.0, 1.0),
            scaled(c[1], 0.4)?.max(0.0),
            hue(c[2])?,
        ],
        Space::Srgb | Space::SrgbLinear => return None,
    };
    Some((to_srgb(space, v), alpha))
}

/// The parts of `args` between commas, slashes and spaces, outside
/// parentheses.
fn split_args(args: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0i32, 0);
    for (i, c) in args.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if depth == 0 && (c == ',' || c == '/' || c.is_whitespace()) => {
                out.push(&args[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&args[start..]);
    out.retain(|s| !s.is_empty());
    out
}

/// A number, and whether it's a percentage. `none` counts as 0.
fn number(text: &str) -> Option<(f64, bool)> {
    if text == "none" {
        return Some((0.0, false));
    }
    if text.ends_with(')') {
        return crate::style::calc_number(text).map(|(n, pct)| (n as f64, pct));
    }
    let (digits, pct) = match text.strip_suffix('%') {
        Some(d) => (d, true),
        None => (text, false),
    };
    let n: f64 = digits.parse().ok()?;
    // (Rust also reads "inf" and "nan".)
    n.is_finite().then_some((n, pct))
}

/// A number, or a percentage of `full`.
fn scaled(text: &str, full: f64) -> Option<f64> {
    let (n, pct) = number(text)?;
    Some(if pct { n / 100.0 * full } else { n })
}

/// An angle in degrees, 0..360.
fn hue(text: &str) -> Option<f64> {
    let unit = |unit: &str, per_turn: f64| {
        let n: f64 = text.strip_suffix(unit)?.parse().ok()?;
        n.is_finite().then_some(n / per_turn * 360.0)
    };
    let deg = unit("deg", 360.0)
        .or_else(|| unit("grad", 400.0))
        .or_else(|| unit("rad", std::f64::consts::TAU))
        .or_else(|| unit("turn", 1.0))
        .or_else(|| number(text).filter(|(_, pct)| !pct).map(|(n, _)| n))?;
    Some(deg.rem_euclid(360.0))
}

/// `color-mix([in <space> [<which way> hue],] <colour> [<%>], <colour> [<%>])`,
/// given what's inside the parentheses.
fn mix(args: &str, current: Option<Color>, depth: usize) -> Option<Rgba> {
    if depth >= MAX_DEPTH {
        return None;
    }
    let args: Vec<&str> = split_top(args, ',').into_iter().map(str::trim).collect();
    let (how, one, two) = match args[..] {
        [how, one, two] => (method(how.strip_prefix("in ")?)?, one, two),
        [one, two] => (method("oklab")?, one, two),
        _ => return None,
    };
    let (c1, p1) = mix_part(one, current, depth)?;
    let (c2, p2) = mix_part(two, current, depth)?;
    let (p1, p2) = match (p1, p2) {
        (None, None) => (50.0, 50.0),
        (Some(p), None) => (p, 100.0 - p),
        (None, Some(p)) => (100.0 - p, p),
        (Some(p), Some(q)) => (p, q),
    };
    let sum = p1 + p2;
    if sum <= 0.0 {
        return None;
    }
    let (rgb, alpha) = blend(how, c1, c2, p2 / sum);
    // Percentages that add up to less than 100 leave the rest see-through.
    Some((rgb, alpha * (sum / 100.0).min(1.0)))
}

/// `<space> [<which way> hue]`, as written after `in`.
pub fn method(text: &str) -> Option<Method> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let (name, way) = match words[..] {
        [name] => (name, None),
        [name, way, "hue"] => (name, Some(way)),
        _ => return None,
    };
    let space = match name {
        "srgb" => Space::Srgb,
        "srgb-linear" => Space::SrgbLinear,
        "hsla" => return None,
        name => space(name)?,
    };
    let way = match way {
        None => Way::Shorter,
        Some(_) if hue_at(space).is_none() => return None,
        Some("shorter") => Way::Shorter,
        Some("longer") => Way::Longer,
        Some("increasing") => Way::Increasing,
        Some("decreasing") => Way::Decreasing,
        Some(_) => return None,
    };
    Some(Method { space, way })
}

/// Which of a space's three numbers is a hue, if any.
fn hue_at(space: Space) -> Option<usize> {
    match space {
        Space::Hsl | Space::Hwb => Some(0),
        Space::Lch | Space::Oklch => Some(2),
        _ => None,
    }
}

/// The colours from `a` to `b` in `steps` equal steps, both ends included.
/// Red, green and blue as shares of 255 times their alpha, and alpha 0..=255.
pub fn ramp(how: Method, a: Color, b: Color, steps: usize) -> Vec<[f32; 4]> {
    (0..=steps)
        .map(|i| {
            let ([r, g, b], alpha) = blend(how, exact(a), exact(b), i as f64 / steps.max(1) as f64);
            let ch = |v: f64| (v.clamp(0.0, 1.0) * alpha * 255.0) as f32;
            [ch(r), ch(g), ch(b), (alpha * 255.0) as f32]
        })
        .collect()
}

fn exact(c: Color) -> Rgba {
    let f = |v: u8| v as f64 / 255.0;
    ([f(c.r), f(c.g), f(c.b)], f(c.a))
}

/// The colour `w` (0..=1) of the way from one to the other.
fn blend(how: Method, (rgb1, a1): Rgba, (rgb2, a2): Rgba, w: f64) -> Rgba {
    let Method { space, way } = how;
    let (c1, c2) = (from_srgb(space, rgb1), from_srgb(space, rgb2));
    let alpha = a1 * (1.0 - w) + a2 * w;
    let mut out = [0.0; 3];
    for i in 0..3 {
        out[i] = if hue_at(space) == Some(i) {
            mix_hues(c1[i], c2[i], w, way)
        } else if alpha > 0.0 {
            // Weighted by alpha, so `transparent` adds no black.
            (c1[i] * a1 * (1.0 - w) + c2[i] * a2 * w) / alpha
        } else {
            0.0
        };
    }
    (to_srgb(space, out), alpha)
}

/// One colour of a `color-mix()`, and its percentage.
fn mix_part(text: &str, current: Option<Color>, depth: usize) -> Option<(Rgba, Option<f64>)> {
    let parts = split_args(text);
    let pct = |s: &str| match number(s) {
        Some((p, true)) if (0.0..=100.0).contains(&p) => Some(p),
        _ => None,
    };
    let (colour, p) = match parts[..] {
        [c] => (c, None),
        [a, b] => match pct(b) {
            Some(p) => (a, Some(p)),
            None => (b, Some(pct(a)?)),
        },
        _ => return None,
    };
    if is_function(colour) {
        return Some((function(colour, current, depth + 1)?, p));
    }
    let c = match colour.strip_prefix('#') {
        Some(hex) => css::parse_hex(hex)?,
        None if colour == "currentcolor" => current?,
        None => css::named_color(colour)?,
    };
    Some((exact(c), p))
}

/// The hue `w` of the way from `a` to `b`. A grey has no hue (NaN): the
/// other colour's is used.
fn mix_hues(a: f64, b: f64, w: f64, way: Way) -> f64 {
    let d = b - a;
    let d = match way {
        Way::Shorter if d > 180.0 => d - 360.0,
        Way::Shorter if d < -180.0 => d + 360.0,
        Way::Longer if d > 0.0 && d < 180.0 => d - 360.0,
        Way::Longer if d > -180.0 && d <= 0.0 => d + 360.0,
        Way::Increasing if d < 0.0 => d + 360.0,
        Way::Decreasing if d > 0.0 => d - 360.0,
        _ => d,
    };
    match (a.is_nan(), b.is_nan()) {
        (true, true) => 0.0,
        (true, false) => b,
        (false, true) => a,
        (false, false) => (a + d * w).rem_euclid(360.0),
    }
}

/// sRGB's curve, undone (and the other way, below).
fn linear(v: f64) -> f64 {
    let a = v.abs();
    let l = if a <= 0.04045 {
        a / 12.92
    } else {
        ((a + 0.055) / 1.055).powf(2.4)
    };
    l.copysign(v)
}

fn gamma(v: f64) -> f64 {
    let a = v.abs();
    let g = if a <= 0.0031308 {
        a * 12.92
    } else {
        1.055 * a.powf(1.0 / 2.4) - 0.055
    };
    g.copysign(v)
}

type Matrix = [[f64; 3]; 3];

fn times(m: &Matrix, v: [f64; 3]) -> [f64; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

// Linear sRGB to the cone responses Oklab starts from, those to Oklab, and
// back (Björn Ottosson's figures).
const RGB_TO_LMS: Matrix = [
    [0.4122214708, 0.5363325363, 0.0514459929],
    [0.2119034982, 0.6806995451, 0.1073969566],
    [0.0883024619, 0.2817188376, 0.6299787005],
];
const LMS_TO_OKLAB: Matrix = [
    [0.2104542553, 0.7936177850, -0.0040720468],
    [1.9779984951, -2.4285922050, 0.4505937099],
    [0.0259040371, 0.7827717662, -0.8086757660],
];
const OKLAB_TO_LMS: Matrix = [
    [1.0, 0.3963377774, 0.2158037573],
    [1.0, -0.1055613458, -0.0638541728],
    [1.0, -0.0894841775, -1.2914855480],
];
const LMS_TO_RGB: Matrix = [
    [4.0767416621, -3.3077115913, 0.2309699292],
    [-1.2684380046, 2.6097574011, -0.3413193965],
    [-0.0041960863, -0.7034186147, 1.7076147010],
];
// Linear sRGB to XYZ as Lab uses it (D50 white), and back (Bruce Lindbloom's).
const RGB_TO_XYZ: Matrix = [
    [0.4360747, 0.3850649, 0.1430804],
    [0.2225045, 0.7168786, 0.0606169],
    [0.0139322, 0.0971045, 0.7141733],
];
const XYZ_TO_RGB: Matrix = [
    [3.1338561, -1.6168667, -0.4906146],
    [-0.9787684, 1.9161415, 0.0334540],
    [0.0719453, -0.2289914, 1.4052427],
];
const D50: [f64; 3] = [0.96422, 1.0, 0.82521];
const LAB_E: f64 = 216.0 / 24389.0;
const LAB_K: f64 = 24389.0 / 27.0;

/// `[lightness, chroma, hue]` as `[lightness, a, b]`.
fn from_polar([l, c, h]: [f64; 3]) -> [f64; 3] {
    let (sin, cos) = h.to_radians().sin_cos();
    [l, c * cos, c * sin]
}

/// The other way, with no hue for greys (a chroma under `grey`).
fn to_polar([l, a, b]: [f64; 3], grey: f64) -> [f64; 3] {
    let c = a.hypot(b);
    let h = if c < grey {
        f64::NAN
    } else {
        b.atan2(a).to_degrees().rem_euclid(360.0)
    };
    [l, c, h]
}

fn to_srgb(space: Space, v: [f64; 3]) -> [f64; 3] {
    match space {
        Space::Srgb => v,
        Space::SrgbLinear => v.map(gamma),
        Space::Hsl => {
            let [h, s, l] = v;
            let a = s * l.min(1.0 - l);
            [0.0, 8.0, 4.0].map(|n| {
                let k = (n + h / 30.0).rem_euclid(12.0);
                l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
            })
        }
        Space::Hwb => {
            let [h, w, b] = v;
            if w + b >= 1.0 {
                return [w / (w + b); 3];
            }
            to_srgb(Space::Hsl, [h, 1.0, 0.5]).map(|c| c * (1.0 - w - b) + w)
        }
        Space::Lab => {
            let [l, a, b] = v;
            let y = (l + 16.0) / 116.0;
            let f = [y + a / 500.0, y, y - b / 200.0];
            let mut xyz = f.map(|f| {
                let cube = f.powi(3);
                if cube > LAB_E {
                    cube
                } else {
                    (116.0 * f - 16.0) / LAB_K
                }
            });
            for (v, white) in xyz.iter_mut().zip(D50) {
                *v *= white;
            }
            times(&XYZ_TO_RGB, xyz).map(gamma)
        }
        Space::Lch => to_srgb(Space::Lab, from_polar(v)),
        Space::Oklab => {
            let lms = times(&OKLAB_TO_LMS, v).map(|v| v.powi(3));
            times(&LMS_TO_RGB, lms).map(gamma)
        }
        Space::Oklch => to_srgb(Space::Oklab, from_polar(v)),
    }
}

/// `rgb` in `space`; a hue is NaN if the colour is a grey.
fn from_srgb(space: Space, rgb: [f64; 3]) -> [f64; 3] {
    match space {
        Space::Srgb => rgb,
        Space::SrgbLinear => rgb.map(linear),
        Space::Hsl | Space::Hwb => {
            // These only describe colours a screen can show.
            let [r, g, b] = rgb.map(|v| v.clamp(0.0, 1.0));
            let (max, min) = (r.max(g).max(b), r.min(g).min(b));
            let d = max - min;
            let h = if d < 1e-6 {
                f64::NAN
            } else if max == r {
                ((g - b) / d).rem_euclid(6.0) * 60.0
            } else if max == g {
                ((b - r) / d + 2.0) * 60.0
            } else {
                ((r - g) / d + 4.0) * 60.0
            };
            if space == Space::Hwb {
                return [h, min, 1.0 - max];
            }
            let l = (max + min) / 2.0;
            let s = if d < 1e-6 { 0.0 } else { (max - l) / l.min(1.0 - l) };
            [h, s, l]
        }
        Space::Lab => {
            let mut xyz = times(&RGB_TO_XYZ, rgb.map(linear));
            for (v, white) in xyz.iter_mut().zip(D50) {
                *v /= white;
            }
            let [x, y, z] = xyz.map(|v| {
                if v > LAB_E {
                    v.cbrt()
                } else {
                    (LAB_K * v + 16.0) / 116.0
                }
            });
            [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
        }
        Space::Lch => to_polar(from_srgb(Space::Lab, rgb), 0.02),
        Space::Oklab => {
            let lms = times(&RGB_TO_LMS, rgb.map(linear)).map(f64::cbrt);
            times(&LMS_TO_OKLAB, lms)
        }
        Space::Oklch => to_polar(from_srgb(Space::Oklab, rgb), 1e-4),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba(text: &str) -> Option<(u8, u8, u8, u8)> {
        parse(text, Some(Color::rgb(255, 0, 0))).map(|c| (c.r, c.g, c.b, c.a))
    }

    #[track_caller]
    fn is(text: &str, r: u8, g: u8, b: u8, a: u8) {
        assert_eq!(rgba(text), Some((r, g, b, a)), "{text}");
    }

    #[test]
    fn hsl_and_hwb() {
        is("hsl(0, 100%, 50%)", 255, 0, 0, 255);
        is("hsl(120 100% 25%)", 0, 128, 0, 255);
        is("hsl(240deg 100% 50% / 50%)", 0, 0, 255, 128);
        is("hsla(240, 100%, 50%, 0.5)", 0, 0, 255, 128);
        is("hsl(0.5turn 100% 50%)", 0, 255, 255, 255);
        is("hsl(-120 100 50)", 0, 0, 255, 255);
        is("hsl(270 50% 40%)", 102, 51, 153, 255); // rebeccapurple
        is("hsl(none 0% 100%)", 255, 255, 255, 255);
        is("hwb(0 0% 0%)", 255, 0, 0, 255);
        is("hwb(270 20% 40%)", 102, 51, 153, 255);
        is("hwb(90 100% 100%)", 128, 128, 128, 255);
    }

    #[test]
    fn lab_and_oklab() {
        // CSS Color 4's own example values for these colours.
        is("oklch(62.796% 0.25768 29.234)", 255, 0, 0, 255);
        is("oklab(62.796% 0.22486 0.12585)", 255, 0, 0, 255);
        is("oklch(51.975% 0.17686 142.495)", 0, 128, 0, 255);
        is("oklch(0.44027 0.1603 303.373)", 102, 51, 153, 255);
        is("lab(46.2775% -47.5621 48.5837)", 0, 128, 0, 255);
        is("lch(46.2775% 67.9892 134.3912)", 0, 128, 0, 255);
        is("oklch(100% 0 0)", 255, 255, 255, 255);
        is("lab(100% 0 0)", 255, 255, 255, 255);
        is("oklch(0% 0 0 / 0.1)", 0, 0, 0, 26);
        // Greener than a screen can show: clipped.
        assert_eq!(rgba("oklch(0.8 0.4 145)").map(|c| (c.0, c.1)), Some((0, 245)));
    }

    #[test]
    fn numbers_worked_out_in_colours() {
        is("hsl(calc(100 + 20) 100% calc(50% / 2))", 0, 128, 0, 255);
        is("hsl(calc(2 * 60deg) 100% 25%)", 0, 128, 0, 255);
        is("rgb(calc(5 * 2) 20 30 / calc(1 - 0.5))", 10, 20, 30, 128);
    }

    #[test]
    fn mixing() {
        is("color-mix(in srgb, red, blue)", 128, 0, 128, 255);
        is("color-mix(in srgb, red 25%, blue)", 64, 0, 191, 255);
        is("color-mix(in srgb, red, 25% blue)", 191, 0, 64, 255);
        is(
            "color-mix(in srgb, #f00 20%, rgb(0, 0, 255) 60%)",
            64,
            0,
            191,
            204,
        );
        is("color-mix(in srgb, white 30%, black 30%)", 128, 128, 128, 153);
        is("color-mix(in srgb-linear, red, blue)", 188, 0, 188, 255);
        is("color-mix(in lab, white, black)", 119, 119, 119, 255);
        is("color-mix(in oklab, white, black)", 99, 99, 99, 255);
        is("color-mix(in oklab, red, blue)", 140, 83, 162, 255);
        is("color-mix(red, blue)", 140, 83, 162, 255);
        // The usual way to make a colour see-through: it stays the same.
        for space in [
            "srgb",
            "srgb-linear",
            "hsl",
            "hwb",
            "lab",
            "lch",
            "oklab",
            "oklch",
        ] {
            let text = format!("color-mix(in {space}, #336699 40%, transparent)");
            is(&text, 0x33, 0x66, 0x99, 102);
            let text = format!("color-mix(in {space}, transparent, transparent)");
            assert_eq!(rgba(&text).map(|c| c.3), Some(0), "{text}");
        }
        // Around the colour wheel: red to blue through magenta, or green.
        is("color-mix(in hsl, red, blue)", 255, 0, 255, 255);
        is("color-mix(in hsl longer hue, red, blue)", 0, 255, 0, 255);
        is("color-mix(in hsl increasing hue, red, blue)", 0, 255, 0, 255);
        is("color-mix(in hsl decreasing hue, red, blue)", 255, 0, 255, 255);
        // White has no hue of its own, so the mix is a pale blue.
        is("color-mix(in hsl, white, blue)", 159, 159, 223, 255);
        is("color-mix(in srgb, currentcolor, blue)", 128, 0, 128, 255);
        is(
            "color-mix(in srgb, color-mix(in srgb, red, blue), hsl(0 0% 0%))",
            64,
            0,
            64,
            255,
        );
        assert_eq!(parse("color-mix(in srgb, currentcolor, blue)", None), None);
    }

    #[test]
    fn nonsense_is_invalid() {
        for bad in [
            "rgb()",
            "rgb(1, 2)",
            "rgb(1 2 3 4 5)",
            "rgb(1 2 x)",
            "rgb(inf 0 0)",
            "rgb(nan 0 0)",
            "hsl(10% 50% 50%)",
            "hsl(10px 50% 50%)",
            "hsl(from red h s l)",
            "oklch(1e999 0 0)",
            "color(display-p3 1 0 0)",
            "color-mix()",
            "color-mix(in srgb, red)",
            "color-mix(in srgb, red, blue, lime)",
            "color-mix(in nowhere, red, blue)",
            "color-mix(in srgb longer hue, red, blue)",
            "color-mix(in hsl sideways hue, red, blue)",
            "color-mix(in srgb, red 0%, blue 0%)",
            "color-mix(in srgb, red 101%, blue)",
            "color-mix(in srgb, red -1%, blue)",
            "color-mix(in srgb, red 5, blue)",
            "color-mix(in srgb, nocolour, blue)",
        ] {
            assert!(is_function(bad), "{bad}");
            assert_eq!(rgba(bad), None, "{bad}");
        }
        for other in [
            "calc(1px)",
            "red",
            "linear-gradient(red, blue)",
            "rgb",
            "(rgb(1 2 3))",
        ] {
            assert!(!is_function(other), "{other}");
        }
    }

    #[test]
    fn extreme_numbers_and_nesting_are_harmless() {
        for f in ["rgb", "hsl", "hwb", "lab", "lch", "oklab", "oklch"] {
            for n in ["1e308", "-1e308", "1e-320", "0", "-0"] {
                let _ = rgba(&format!("{f}({n} {n} {n} / {n})"));
                let _ = rgba(&format!("color-mix(in {f}, {f}({n} {n} {n}), {f}(0 {n} 0))"));
            }
        }
        let nest = |n: usize| format!("{}red{}", "color-mix(in srgb, ".repeat(n), ", red)".repeat(n));
        assert_eq!(rgba(&nest(MAX_DEPTH)), Some((255, 0, 0, 255)));
        assert_eq!(rgba(&nest(MAX_DEPTH + 1)), None);
        let start = std::time::Instant::now();
        assert_eq!(rgba(&nest(200_000)), None);
        assert!(start.elapsed().as_secs() < 1, "{:?}", start.elapsed());
    }
}
