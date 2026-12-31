//! A provider may leak its native tool envelope into ordinary assistant text.
//! Recognize only opening markers. Never interpret a name or any arguments.
const MARKERS: &[&str] = &[
    "<atem:function_calls>",
    "<atem:invoke ",
    "<tool_call>",
    "<function_calls>",
];

#[derive(Default)]
pub(super) struct PublicText {
    prefix: String,
    code: Option<(char, usize)>,
    delimiter: Option<(char, usize)>,
    pub leaked: bool,
}

impl PublicText {
    // Preserve quoted inline and fenced Markdown examples. Delimiters and
    // marker prefixes can both straddle arbitrary provider/transport chunks.
    fn in_code(&mut self, ch: char) -> bool {
        if let Some((d, width)) = self.delimiter.take() {
            if ch == d {
                self.delimiter = Some((d, width + 1));
                return true;
            }
            match self.code {
                None if d == '`' || width >= 3 => self.code = Some((d, width)),
                Some((open, n)) if d == open && (width == n || (n >= 3 && width > n)) => {
                    self.code = None;
                }
                _ => (),
            }
        }
        if ch == '`' || ch == '~' {
            self.delimiter = Some((ch, 1));
            return true;
        }
        self.code.is_some()
    }

    pub fn push(&mut self, text: &str) -> String {
        let mut visible = String::with_capacity(text.len());
        for ch in text.chars() {
            if self.leaked {
                break;
            }
            if self.in_code(ch) {
                visible.push_str(&self.prefix);
                self.prefix.clear();
                visible.push(ch);
                continue;
            }
            if !self.prefix.is_empty() {
                self.prefix.push(ch);
                let tag = self.prefix.trim_start_matches('\\');
                if MARKERS.contains(&tag) {
                    self.leaked = true;
                    self.prefix.clear();
                    break;
                }
                if !tag.is_empty() && MARKERS.iter().any(|marker| marker.starts_with(tag)) {
                    continue;
                }
                self.prefix.pop();
                visible.push_str(&self.prefix);
                self.prefix.clear();
            }
            if ch == '<' || ch == '\\' {
                self.prefix.push(ch);
            } else {
                visible.push(ch);
            }
        }
        visible
    }

    pub fn finish(self) -> String {
        self.prefix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_markers_at_every_stream_boundary() {
        for marker in MARKERS {
            for escape in ["", "\\"] {
                let s = format!("Progress. {escape}{marker}private");
                for i in 0..=s.len() {
                    let mut filter = PublicText::default();
                    let mut out = filter.push(&s[..i]);
                    out += &filter.push(&s[i..]);
                    assert!(filter.leaked);
                    assert_eq!(out + &filter.finish(), "Progress. ");
                }
            }
        }
    }

    #[test]
    fn preserves_markdown_examples_and_near_matches() {
        for s in [
            "Inline `<atem:function_calls>` and 5 < 6",
            "```xml\n<atem:function_calls> <atem:invoke name=\"list\">\n```",
            "~~~\n<tool_call>\n~~~",
            "a <b> 🍃 \\path\\\\end <atem:func",
            "Île <<abc> and \\",
        ] {
            let mut filter = PublicText::default();
            let mut output = String::new();
            for c in s.chars() {
                output += &filter.push(&c.to_string());
            }
            assert!(!filter.leaked);
            assert_eq!(output + &filter.finish(), s);
        }
    }
}
