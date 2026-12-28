//! Design-token contrast guard (designsystem.md §1).
//!
//! `include_str!` reads `web/tokens.css` at compile time, so this always
//! audits the palette the app actually ships. The checks mirror what the
//! CSS really renders — including the composited backgrounds
//! (`.seg`'s `--active` wash, `.dash-warning`'s tinted panel) — because
//! a token can pass against a flat surface and still fail on top of one.

/// WCAG 2.1 AA. Normal-size text needs 4.5:1; non-text UI such as focus
/// rings and status dots needs 3:1.
const TEXT_MIN: f64 = 4.5;
const INDICATOR_MIN: f64 = 3.0;

const TOKENS: &str = include_str!("../../web/tokens.css");

type Rgb = [f64; 3];

/// Extracts the declarations of the first block whose header matches.
fn block(header: &str) -> String {
    let start = TOKENS
        .find(header)
        .unwrap_or_else(|| panic!("tokens.css has no {header} block"));
    let open = start + TOKENS[start..].find('{').expect("header without a block");
    let mut depth = 0usize;
    for (i, ch) in TOKENS[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return TOKENS[open + 1..open + i].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced braces in the {header} block");
}

/// Removes `/* … */` so a comment mentioning a token (or containing a `;`)
/// can never be mistaken for a declaration.
fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `--name: value;` pairs. Comments are stripped first and values are
/// split on `;`, so a `var()` inside `color-mix()` can never be mistaken
/// for a declaration.
fn parse(block: &str) -> std::collections::HashMap<String, String> {
    let block = strip_comments(block);
    let mut out = std::collections::HashMap::new();
    for entry in block.split(';') {
        let entry = entry.trim();
        if !entry.starts_with("--") {
            continue;
        }
        let Some(colon) = entry.find(':') else {
            continue;
        };
        out.insert(
            entry[..colon].trim().to_string(),
            entry[colon + 1..].trim().to_string(),
        );
    }
    out
}

/// Follows `var(--x)` chains the way the browser does.
fn resolve(
    map: &std::collections::HashMap<String, String>,
    name: &str,
    depth: u8,
) -> Option<String> {
    let value = map.get(name)?;
    if depth > 8 {
        return None;
    }
    match value.strip_prefix("var(").and_then(|s| s.strip_suffix(')')) {
        Some(inner) => resolve(map, inner.trim(), depth + 1),
        None => Some(value.clone()),
    }
}

fn hex_to_rgb(raw: &str) -> Option<Rgb> {
    let digits = raw.trim().strip_prefix('#')?;
    let expanded: String = if digits.len() == 3 {
        digits.chars().flat_map(|c| [c, c]).collect()
    } else {
        digits.to_string()
    };
    if expanded.len() != 6 {
        return None;
    }
    let mut out = [0.0; 3];
    for (i, pair) in expanded.as_bytes().chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()? as f64;
    }
    Some(out)
}

fn channel(v: f64) -> f64 {
    let v = v / 255.0;
    if v <= 0.03928 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(c: Rgb) -> f64 {
    0.2126 * channel(c[0]) + 0.7152 * channel(c[1]) + 0.0722 * channel(c[2])
}

/// WCAG contrast ratio — symmetric, so order does not matter.
fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Reproduces `color-mix(in srgb, fg p%, bg)`.
fn mix(fg: Rgb, bg: Rgb, p: f64) -> Rgb {
    let mut out = [0.0; 3];
    for i in 0..3 {
        out[i] = fg[i] * p + bg[i] * (1.0 - p);
    }
    out
}

struct Theme {
    name: &'static str,
    map: std::collections::HashMap<String, String>,
    dark: bool,
}

impl Theme {
    fn new(name: &'static str, dark: bool) -> Self {
        // The dark block only overrides what changes; aliases declared in
        // :root (--ink, --muted, --faint…) inherit, so merge the two.
        let mut map = parse(&block(":root {"));
        if dark {
            map.extend(parse(&block("[data-theme=\"dark\"] {")));
        }
        Self { name, map, dark }
    }

    fn token(&self, name: &str) -> Rgb {
        let raw = resolve(&self.map, name, 0)
            .unwrap_or_else(|| panic!("{} theme is missing {name}", self.name));
        hex_to_rgb(&raw)
            .unwrap_or_else(|| panic!("{} theme: {name} is not a hex color: {raw}", self.name))
    }

    fn assert_min(&self, what: &str, fg: Rgb, bg: Rgb, min: f64) {
        let r = contrast(fg, bg);
        assert!(
            r >= min,
            "{} theme: {what} is {r:.2}:1, below the required {min}:1",
            self.name
        );
    }
}

/// Every text pair the UI actually renders, plus the non-text indicators.
fn audit(theme: &Theme) {
    let text = theme.token("--text");
    let text2 = theme.token("--text-2");
    let muted = theme.token("--text-muted");
    let accent = theme.token("--accent");
    let accent_hover = theme.token("--accent-hover");
    let accent_soft = theme.token("--accent-soft");
    let surface2 = theme.token("--surface-2");
    let (bg, sidebar, surface) = (
        theme.token("--bg"),
        theme.token("--sidebar"),
        theme.token("--surface"),
    );
    let (error, success, warning) = (
        theme.token("--error"),
        theme.token("--success"),
        theme.token("--warning"),
    );

    // The three tiers against every flat surface they sit on.
    for (where_, s) in [("bg", bg), ("sidebar", sidebar), ("surface", surface)] {
        theme.assert_min(&format!("text on {where_}"), text, s, TEXT_MIN);
        theme.assert_min(&format!("text-2 on {where_}"), text2, s, TEXT_MIN);
        theme.assert_min(&format!("muted on {where_}"), muted, s, TEXT_MIN);
        theme.assert_min(&format!("accent on {where_}"), accent, s, TEXT_MIN);
        theme.assert_min(&format!("error on {where_}"), error, s, TEXT_MIN);
        theme.assert_min(&format!("success on {where_}"), success, s, TEXT_MIN);
        theme.assert_min(&format!("warning on {where_}"), warning, s, TEXT_MIN);
    }

    // Component-specific backgrounds.
    theme.assert_min("text on surface-2", text, surface2, TEXT_MIN);
    theme.assert_min("accent on surface-2", accent, surface2, TEXT_MIN);
    theme.assert_min(
        "accent on accent-soft (selected segment)",
        accent,
        accent_soft,
        TEXT_MIN,
    );
    theme.assert_min("accent-hover on bg", accent_hover, bg, TEXT_MIN);

    // Composited backgrounds: --active is a wash of --text over the card,
    // and .dash-warning tints its panel with 10% of --warning.
    let active = mix(text, surface, 0.08);
    theme.assert_min(
        "text-2 on the --active wash (.seg)",
        text2,
        active,
        TEXT_MIN,
    );
    let warning_tint = mix(warning, surface, 0.10);
    theme.assert_min(
        "text-2 on the warning tint (.dash-warning body)",
        text2,
        warning_tint,
        TEXT_MIN,
    );
    theme.assert_min(
        "text on the warning tint (.dash-warning title)",
        text,
        warning_tint,
        TEXT_MIN,
    );

    // Non-text: focus rings and status dots only need 3:1.
    theme.assert_min("focus ring on bg", accent, bg, INDICATOR_MIN);
    theme.assert_min("focus ring on surface", accent, surface, INDICATOR_MIN);
    theme.assert_min("success dot on surface", success, surface, INDICATOR_MIN);
    theme.assert_min("warning dot on surface", warning, surface, INDICATOR_MIN);
    theme.assert_min("error dot on surface", error, surface, INDICATOR_MIN);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_palette_meets_wcag_aa() {
        audit(&Theme::new("light", false));
    }

    #[test]
    fn dark_palette_meets_wcag_aa() {
        audit(&Theme::new("dark", true));
    }

    /// The tiers are a deliberate ladder, not three interchangeable greys:
    /// collapsing `--text-muted` into `--text-2` is exactly the mistake
    /// this guard exists to catch, so the steps must stay apart AND in
    /// order (darker -> lighter in the light theme, reversed in the dark).
    #[test]
    fn text_tiers_stay_visibly_distinct() {
        for theme in [Theme::new("light", false), Theme::new("dark", true)] {
            let (a, b, c) = (
                theme.token("--text"),
                theme.token("--text-2"),
                theme.token("--text-muted"),
            );
            let (step1, step2) = (contrast(a, b), contrast(b, c));

            assert!(
                step1 >= 1.25 && step2 >= 1.25,
                "{} theme: text tiers collapsed (steps {step1:.2} / {step2:.2})",
                theme.name
            );

            let (la, lb, lc) = (luminance(a), luminance(b), luminance(c));
            let ordered = if theme.dark {
                la > lb && lb > lc
            } else {
                la < lb && lb < lc
            };
            assert!(
                ordered,
                "{} theme: text tiers are out of order ({} / {} / {})",
                theme.name, la, lb, lc
            );
        }
    }
}
