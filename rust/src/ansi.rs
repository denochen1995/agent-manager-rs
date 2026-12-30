use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};

/// Parse ANSI SGR escape sequences from `tmux capture-pane -p -e` into Ratatui `Text`.
pub fn parse_ansi_text(input: &str) -> Text<'static> {
    let mut lines = Vec::new();
    let mut style = Style::default();

    for raw_line in input.split('\n') {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut buf = String::new();
        let bytes = raw_line.as_bytes();
        let mut i = 0;

        while i < bytes.len() {
            if bytes[i] == 0x1b {
                if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                    // Flush current text buffer before style change
                    if !buf.is_empty() {
                        spans.push(Span::styled(std::mem::take(&mut buf), style));
                    }
                    // Find CSI final byte (0x40..=0x7E)
                    let mut j = i + 2;
                    while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                        j += 1;
                    }
                    if j < bytes.len() {
                        if bytes[j] == b'm' {
                            let params = &raw_line[i + 2..j];
                            apply_sgr(params, &mut style);
                        }
                        i = j + 1;
                        continue;
                    }
                } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                    // Skip OSC sequence until BEL (\x07) or ST (\x1b\\)
                    let mut j = i + 2;
                    while j < bytes.len() {
                        if bytes[j] == 0x07 {
                            j += 1;
                            break;
                        }
                        if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                            j += 2;
                            break;
                        }
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                i += 1;
                continue;
            }

            // Advance by UTF-8 char
            if let Some(ch) = raw_line[i..].chars().next() {
                if ch != '\r' {
                    buf.push(ch);
                }
                i += ch.len_utf8();
            } else {
                i += 1;
            }
        }

        if !buf.is_empty() {
            spans.push(Span::styled(buf, style));
        }
        lines.push(Line::from(spans));
    }

    Text::from(lines)
}

fn apply_sgr(params: &str, style: &mut Style) {
    if params.is_empty() {
        *style = Style::default();
        return;
    }
    let nums: Vec<u16> = params
        .split(';')
        .map(|s| s.parse::<u16>().unwrap_or(0))
        .collect();

    let mut idx = 0;
    while idx < nums.len() {
        match nums[idx] {
            0 => *style = Style::default(),
            1 => *style = style.add_modifier(Modifier::BOLD),
            2 => *style = style.add_modifier(Modifier::DIM),
            3 => *style = style.add_modifier(Modifier::ITALIC),
            4 => *style = style.add_modifier(Modifier::UNDERLINED),
            7 => *style = style.add_modifier(Modifier::REVERSED),
            22 => *style = style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => *style = style.remove_modifier(Modifier::ITALIC),
            24 => *style = style.remove_modifier(Modifier::UNDERLINED),
            27 => *style = style.remove_modifier(Modifier::REVERSED),
            30..=37 => *style = style.fg(ansi_16(nums[idx] - 30, false)),
            90..=97 => *style = style.fg(ansi_16(nums[idx] - 90, true)),
            39 => *style = style.fg(Color::Reset),
            40..=47 => *style = style.bg(ansi_16(nums[idx] - 40, false)),
            100..=107 => *style = style.bg(ansi_16(nums[idx] - 100, true)),
            49 => *style = style.bg(Color::Reset),
            38 | 48 => {
                let is_fg = nums[idx] == 38;
                if idx + 2 < nums.len() && nums[idx + 1] == 5 {
                    let c = Color::Indexed(nums[idx + 2] as u8);
                    *style = if is_fg { style.fg(c) } else { style.bg(c) };
                    idx += 2;
                } else if idx + 4 < nums.len() && nums[idx + 1] == 2 {
                    let c = Color::Rgb(nums[idx + 2] as u8, nums[idx + 3] as u8, nums[idx + 4] as u8);
                    *style = if is_fg { style.fg(c) } else { style.bg(c) };
                    idx += 4;
                }
            }
            _ => {}
        }
        idx += 1;
    }
}

fn ansi_16(code: u16, bright: bool) -> Color {
    match (code, bright) {
        (0, false) => Color::Black,
        (1, false) => Color::Red,
        (2, false) => Color::Green,
        (3, false) => Color::Yellow,
        (4, false) => Color::Blue,
        (5, false) => Color::Magenta,
        (6, false) => Color::Cyan,
        (7, false) => Color::Gray,
        (0, true) => Color::DarkGray,
        (1, true) => Color::LightRed,
        (2, true) => Color::LightGreen,
        (3, true) => Color::LightYellow,
        (4, true) => Color::LightBlue,
        (5, true) => Color::LightMagenta,
        (6, true) => Color::LightCyan,
        (7, true) => Color::White,
        _ => Color::Reset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sgr_colors_and_truecolor() {
        let raw = "\x1b[38;2;255;100;0mhello\x1b[0m \x1b[1;32mworld\x1b[0m";
        let txt = parse_ansi_text(raw);
        assert_eq!(txt.lines.len(), 1);
        let spans = &txt.lines[0].spans;
        assert_eq!(spans[0].content, "hello");
        assert_eq!(spans[0].style.fg, Some(Color::Rgb(255, 100, 0)));
        assert_eq!(spans[2].content, "world");
        assert_eq!(spans[2].style.fg, Some(Color::Green));
        assert!(spans[2].style.add_modifier.contains(Modifier::BOLD));
    }
}
