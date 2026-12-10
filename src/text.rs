//! String helpers: the same rules for cutting, padding and time labels as in the bash
//! version. Length is counted in characters everywhere, not in bytes.

use std::io::{self, Write};

use chrono::{DateTime, Local};
use serde_json::Value;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::config::env_nonempty;
use crate::tr;

/// The text of a JSON value: a string as it is, anything else as compact JSON.
pub fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Turns text into one line: line breaks and tabs become one space, spaces at the edges
/// are removed.
pub fn oneline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_break = false;
    for ch in text.chars() {
        if matches!(ch, '\n' | '\r' | '\t') {
            if !in_break {
                out.push(' ');
            }
            in_break = true;
        } else {
            out.push(ch);
            in_break = false;
        }
    }
    out.trim_matches(' ').to_string()
}

/// Cuts text to `max` characters; cut text ends with an ellipsis.
pub fn clip(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// Makes text exactly `width` characters: cuts off the excess, pads the shortfall with spaces.
pub fn pad(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len >= width {
        text.chars().take(width).collect()
    } else {
        format!("{text}{}", " ".repeat(width - len))
    }
}

/// The width of text in terminal cells: wide characters take two.
pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Cuts text to `max` terminal cells; cut text ends with an ellipsis.
pub fn clip_cells(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let cells = ch.width().unwrap_or(0);
        if used + cells > max - 1 {
            break;
        }
        out.push(ch);
        used += cells;
    }
    out.push('…');
    out
}

/// Makes text exactly `cells` terminal cells: replaces the excess with an ellipsis, pads the
/// shortfall with spaces.
pub fn fit(text: &str, cells: usize) -> String {
    let mut out = clip_cells(text, cells);
    let used = width(&out);
    out.push_str(&" ".repeat(cells.saturating_sub(used)));
    out
}

/// Splits text into lines no wider than `cells` cells. Wraps at spaces; a word longer than
/// a line is cut.
pub fn wrap(text: &str, cells: usize) -> Vec<String> {
    let cells = cells.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in text.split_whitespace() {
        let word_cells = width(word);
        if used > 0 && used + 1 + word_cells <= cells {
            line.push(' ');
            line.push_str(word);
            used += 1 + word_cells;
            continue;
        }
        if used > 0 {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        for ch in word.chars() {
            let ch_cells = ch.width().unwrap_or(0);
            if used + ch_cells > cells {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            line.push(ch);
            used += ch_cells;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// The path with `~` instead of the home directory.
pub fn home_relative(path: &str) -> String {
    match env_nonempty("HOME") {
        Some(home) if path == home => "~".to_string(),
        Some(home) => match path.strip_prefix(&format!("{home}/")) {
            Some(rest) => format!("~/{rest}"),
            None => path.to_string(),
        },
        None => path.to_string(),
    }
}

/// Text without Markdown markup: in one line of a table, asterisks and hashes only get in the way.
pub fn unmarked(text: &str) -> String {
    let cleaned: String = text.chars().filter(|ch| !matches!(ch, '*' | '`')).collect();
    cleaned.trim_start_matches(['#', ' ']).to_string()
}

/// Local time in the given format; empty if the timestamp is invalid.
pub fn local_time(ts: i64, format: &str) -> String {
    DateTime::from_timestamp(ts, 0)
        .map(|time| time.with_timezone(&Local).format(format).to_string())
        .unwrap_or_default()
}

/// The Latin letter of the same key in the Russian or Ukrainian layout: the panel can be
/// controlled without switching the layout.
pub fn latin_key(ch: char) -> char {
    match ch {
        'й' | 'Й' => 'q',
        'ф' => 'a',
        'ч' | 'Ч' => 'x',
        'Ф' => 'A',
        'п' | 'П' => 'g',
        'т' | 'Т' => 'n',
        'д' | 'Д' => 'l',
        'о' | 'О' => 'j',
        'л' | 'Л' => 'k',
        'в' | 'В' => 'd',
        'к' | 'К' => 'r',
        'г' | 'Г' => 'u',
        'р' | 'Р' => 'h',
        'е' | 'Е' => 't',
        // Ukrainian layout: `і` stands in place of `ы`.
        'ы' | 'і' => 's',
        'Ы' | 'І' => 'S',
        other => other,
    }
}

/// An age for a table column, at most four characters wide: `45s`, `12m`, `3h`, `2d`.
pub fn age(seconds: i64) -> String {
    let d = seconds.max(0);
    if d < 60 {
        tr!("{d}s", "{d}с", "{d}с")
    } else if d < 3600 {
        minutes(d / 60)
    } else if d < 86400 {
        hours(d / 3600)
    } else {
        let days = d / 86400;
        tr!("{days}d", "{days}д", "{days}д")
    }
}

/// The duration of a turn for a notification: `45s`, `12m`, `1h 5m`.
pub fn dur(seconds: i64) -> String {
    let d = seconds.max(0);
    if d < 60 {
        tr!("{d}s", "{d}с", "{d}с")
    } else if d < 3600 {
        minutes(d / 60)
    } else {
        format!("{} {}", hours(d / 3600), minutes((d % 3600) / 60))
    }
}

/// Minutes in short: `12m`.
pub fn minutes(count: i64) -> String {
    tr!("{count}m", "{count}м", "{count}хв")
}

/// Hours in short: `3h`.
pub fn hours(count: i64) -> String {
    tr!("{count}h", "{count}ч", "{count}г")
}

/// Prints text to stdout. Silently ignores a write error (for example, a closed pipe in
/// `disp ls | head`): crashing because of it would be worse.
pub fn emit(text: &str) {
    let mut out = io::stdout().lock();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// Prints a line to stderr, ignoring a write error.
pub fn warn(text: &str) {
    let mut err = io::stderr().lock();
    let _ = err.write_all(text.as_bytes());
    let _ = err.write_all(b"\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_fit_their_column_in_every_language() {
        use crate::i18n::{Lang, scoped};
        for lang in Lang::ALL {
            let _lang = scoped(lang);
            for seconds in [59, 3_599, 86_399, 999 * 86_400] {
                let shown = age(seconds);
                assert!(width(&shown) <= 4, "{lang:?}: {shown}");
            }
        }
        let _uk = scoped(Lang::Uk);
        assert_eq!((age(59), age(720), age(7200)), ("59с".into(), "12хв".into(), "2г".into()));
        assert_eq!(dur(3900), "1г 5хв");
        let _en = scoped(Lang::En);
        assert_eq!((age(59), dur(3900)), ("59s".into(), "1h 5m".into()));
    }

    #[test]
    fn oneline_collapses_breaks_and_trims() {
        assert_eq!(
            oneline("Собери билд под macOS\nи подпиши его"),
            "Собери билд под macOS и подпиши его"
        );
        assert_eq!(oneline("  a\r\n\tb  "), "a b");
    }

    #[test]
    fn clip_counts_characters_not_bytes() {
        assert_eq!(clip("привет", 6), "привет");
        assert_eq!(clip("привет", 4), "при…");
        assert_eq!(clip("привет", 0), "");
    }

    #[test]
    fn pad_truncates_and_fills() {
        assert_eq!(pad("ЖДЁТ", 6), "ЖДЁТ  ");
        assert_eq!(pad("работает", 4), "рабо");
    }

    #[test]
    fn cells_account_for_wide_characters() {
        assert_eq!(width("задача"), 6);
        assert_eq!(width("日本"), 4);
        assert_eq!(clip_cells("日本語のタイトル", 7), "日本語…");
        assert_eq!(clip_cells("привет", 4), "при…");
        assert_eq!(fit("ok", 4), "ok  ");
        assert_eq!(fit("日本語", 4), "日… ");
        assert_eq!(fit("привет", 0), "");
    }

    #[test]
    fn wrap_breaks_on_spaces_and_cuts_long_words() {
        assert_eq!(
            wrap("Собери билд под macOS и подпиши его", 12),
            ["Собери билд", "под macOS и", "подпиши его"]
        );
        assert_eq!(wrap("абвгдежз", 3), ["абв", "где", "жз"]);
        assert_eq!(wrap("  ", 5), Vec::<String>::new());
    }

    #[test]
    fn age_and_dur_use_the_same_units_as_the_script() {
        assert_eq!(age(59), "59с");
        assert_eq!(age(360), "6м");
        assert_eq!(age(7200), "2ч");
        assert_eq!(age(3 * 86400), "3д");
        assert_eq!(dur(900), "15м");
        assert_eq!(dur(3900), "1ч 5м");
    }
}
