#[derive(Clone, Debug, PartialEq)]
pub struct Color(String);

impl Color {
    pub(crate) fn new(value: &str) -> Result<Self, String> {
        let trimmed = value.trim();
        let Some(digits) = trimmed.strip_prefix('#') else {
            return Err(format!("bad colour '{value}': use #rrggbb or #rrggbbaa"));
        };
        if !matches!(digits.len(), 6 | 8) || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("bad colour '{value}': use #rrggbb or #rrggbbaa"));
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn rgba(&self) -> ([f64; 3], f64) {
        let digits = self.0.trim().strip_prefix('#').expect("validated color");
        let channel = |i| u8::from_str_radix(&digits[i..i + 2], 16).expect("validated hex") as f64;
        let alpha = if digits.len() == 8 {
            channel(6) / 255.
        } else {
            1.
        };
        ([channel(0), channel(2), channel(4)], alpha)
    }
}

pub(crate) fn mix(a: &Color, b: &Color, f: f64) -> String {
    let (a_rgb, a_alpha) = a.rgba();
    let (b_rgb, b_alpha) = b.rgba();
    let channel = |x: f64, y: f64| (x + (y - x) * f).round_ties_even() as u8;
    let mut result = String::from("#");
    for (x, y) in a_rgb.into_iter().zip(b_rgb) {
        result.push_str(&format!("{:02x}", channel(x, y)));
    }
    if a.0.trim().len() == 9 || b.0.trim().len() == 9 {
        let alpha = ((a_alpha + (b_alpha - a_alpha) * f) * 255.).round_ties_even() as u8;
        result.push_str(&format!("{alpha:02x}"));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_color_grammar_and_preserves_endpoints() {
        let value = Color::new(" #AAbbCC80 ").unwrap();
        assert_eq!(value.as_str(), " #AAbbCC80 ");
        assert!(Color::new("#abc").is_err());
        assert!(Color::new("#123456\n").is_ok());
        assert!(Color::new(" #12 456").is_err());
    }
}
