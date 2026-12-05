//! kitty's live colours, from `get-colors`.

use std::collections::BTreeMap;

use serde_json::json;

use crate::rc::Kitty;

/// `get-colors`' text as a map: `key value` per line, values as kitty gives
/// them (`#rrggbb`, or `none`).
pub fn parse_colors(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            Some((words.next()?.to_string(), words.next()?.to_string()))
        })
        .collect()
}

/// The terminal palette: foreground, background and the 16 ANSI colours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Palette {
    pub foreground: String,
    pub background: String,
    /// `color0` to `color15`.
    pub ansi: [String; 16],
}

/// The palette out of a [`parse_colors`] map; None if any of it is missing.
pub fn palette(colors: &BTreeMap<String, String>) -> Option<Palette> {
    let get = |key: &str| colors.get(key).filter(|v| v.starts_with('#')).cloned();
    let mut ansi: [String; 16] = Default::default();
    for (i, slot) in ansi.iter_mut().enumerate() {
        *slot = get(&format!("color{i}"))?;
    }
    Some(Palette {
        foreground: get("foreground")?,
        background: get("background")?,
        ansi,
    })
}

impl Kitty {
    /// The live palette, over the socket only.
    pub fn palette(&self) -> Option<Palette> {
        palette(&parse_colors(&self.rc_text("get-colors", json!({}))?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let mut text = String::from("foreground   #e0def4\nbackground #191724\nbell_border_color none\n");
        for i in 0..16 {
            text.push_str(&format!("color{i} #0000{i:02x}\n"));
        }
        let p = palette(&parse_colors(&text)).unwrap();
        assert_eq!(p.background, "#191724");
        assert_eq!(p.ansi[15], "#00000f");
        assert!(palette(&parse_colors("foreground #fff")).is_none());
    }
}
