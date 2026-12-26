#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    /// 0.0 to 1.0
    pub alpha: f64,
}

/// Parses a colour only if it is the whole input, so a CSS snippet like
/// `color: #fff;` gets no swatch.
pub fn parse(input: &str) -> Option<Color> {
    let text = input.trim();
    if text.len() > 64 {
        return None;
    }
    if let Some(hex) = text.strip_prefix('#') {
        return parse_hex(hex);
    }

    let lower = text.to_ascii_lowercase();
    let (name, args) = lower.strip_suffix(')')?.split_once('(')?;
    let args: Vec<&str> = args.split(',').map(str::trim).collect();
    let (&[a, b, c], rest) = args.split_first_chunk::<3>()?;
    let alpha = match rest {
        [] => 1.0,
        [a] => number(a)?.min(1.0),
        _ => return None,
    };

    let [r, g, b] = match name.trim_end() {
        "rgb" | "rgba" => [channel(a)?, channel(b)?, channel(c)?],
        "hsl" | "hsla" => hsl_to_rgb(
            number(a.strip_suffix("deg").unwrap_or(a))?,
            number(b.strip_suffix('%')?)?.min(100.0) / 100.0,
            number(c.strip_suffix('%')?)?.min(100.0) / 100.0,
        ),
        _ => return None,
    };
    Some(Color { r, g, b, alpha })
}

fn parse_hex(hex: &str) -> Option<Color> {
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let full = match hex.len() {
        3 | 4 => hex.chars().flat_map(|c| [c, c]).collect(),
        6 | 8 => hex.to_owned(),
        _ => return None,
    };
    let byte = |i: usize| u8::from_str_radix(&full[i..i + 2], 16).ok();
    Some(Color {
        r: byte(0)?,
        g: byte(2)?,
        b: byte(4)?,
        alpha: if full.len() == 8 {
            f64::from(byte(6)?) / 255.0
        } else {
            1.0
        },
    })
}

/// Digits and dots only: `f64::parse` alone would also accept `-1`, `1e3` and `inf`.
fn number(s: &str) -> Option<f64> {
    if s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        s.parse().ok()
    } else {
        None
    }
}

fn channel(s: &str) -> Option<u8> {
    if s.len() > 3 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u16>().ok().map(|n| n.min(255) as u8)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h = (h % 360.0) / 60.0;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let rgb = match h as u8 {
        0 => [c, x, 0.0],
        1 => [x, c, 0.0],
        2 => [0.0, c, x],
        3 => [0.0, x, c],
        4 => [x, 0.0, c],
        _ => [c, 0.0, x],
    };
    rgb.map(|v| ((v + l - c / 2.0) * 255.0).round() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(input: &str) -> Option<(u8, u8, u8)> {
        parse(input).map(|c| (c.r, c.g, c.b))
    }

    #[test]
    fn accepts_whole_colour_values() {
        for text in [
            "#F50",
            "#f50f",
            "#FF5500",
            "  #FF5500  ",
            "#FF550080",
            "rgb(255, 85, 0)",
            "RGBA(255,85,0,0.5)",
            "rgb(999, 85, 0)",
            "hsl(20, 100%, 50%)",
            "hsl(380deg, 100%, 50%)",
        ] {
            assert_eq!(rgb(text), Some((255, 85, 0)), "{text}");
        }
        assert_eq!(rgb("hsl(240, 100%, 50%)"), Some((0, 0, 255)));
    }

    #[test]
    fn reads_alpha() {
        assert_eq!(parse("#F50").unwrap().alpha, 1.0);
        assert_eq!(parse("rgba(255, 85, 0, 0.5)").unwrap().alpha, 0.5);
        assert!((parse("#FF550080").unwrap().alpha - 0.5).abs() < 0.01);
    }

    #[test]
    fn rejects_everything_else() {
        for text in [
            "",
            "red",
            "color: #ff5500;",
            "#ff",
            "#ggg",
            "#éé",
            "rgb(1,2)",
            "rgb(1,2,3,)",
            "rgb(-1,2,3)",
            "rgb(1,2,3,4,5)",
            "hsl(20, 100, 50)",
            "hsl(inf, 1%, 1%)",
            "foo(1,2,3)",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
        assert_eq!(parse(&"#".repeat(100)), None);
    }
}
