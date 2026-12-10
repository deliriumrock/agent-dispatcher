//! The interface language: English, Russian, Ukrainian.
//!
//! The language is `DISP_LANG` (`en`, `ru`, `uk`) in the environment or in the settings file,
//! otherwise the system language (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG`), otherwise
//! English. Strings are translated in place by the macros `tr!` and `t!`: all three languages
//! stand side by side, and the compiler does not let you forget one of them.

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::config::{Paths, Settings, env_nonempty};

/// The interface language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    /// English: for everyone whose language is neither Russian nor Ukrainian.
    #[default]
    En,
    /// Russian.
    Ru,
    /// Ukrainian.
    Uk,
}

impl Lang {
    /// All languages in order.
    pub const ALL: [Lang; 3] = [Lang::En, Lang::Ru, Lang::Uk];

    /// The language by its code: `en`, `ru`, `uk` (and `ua`), with or without a region and
    /// an encoding (`ru_RU.UTF-8`, `uk-UA`). `None`: a language not among the three.
    pub fn parse(code: &str) -> Option<Lang> {
        let base = code
            .trim()
            .split(['_', '-', '.', '@'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match base.as_str() {
            "en" => Some(Lang::En),
            "ru" => Some(Lang::Ru),
            "uk" | "ua" => Some(Lang::Uk),
            _ => None,
        }
    }

    /// The language code: `en`, `ru`, `uk`.
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Ru => "ru",
            Lang::Uk => "uk",
        }
    }

    fn index(self) -> u8 {
        match self {
            Lang::En => 1,
            Lang::Ru => 2,
            Lang::Uk => 3,
        }
    }

    fn from_index(index: u8) -> Option<Lang> {
        Lang::ALL.into_iter().find(|lang| lang.index() == index)
    }
}

/// The language of the program; 0: not found yet.
static GLOBAL: AtomicU8 = AtomicU8::new(0);

thread_local! {
    /// The language of the current thread, if `scoped` set it.
    static LOCAL: Cell<Option<Lang>> = const { Cell::new(None) };
}

/// The interface language. Found once per process (see `detect`).
pub fn lang() -> Lang {
    if let Some(lang) = LOCAL.with(Cell::get) {
        return lang;
    }
    if let Some(lang) = Lang::from_index(GLOBAL.load(Ordering::Relaxed)) {
        return lang;
    }
    let lang = detect();
    GLOBAL.store(lang.index(), Ordering::Relaxed);
    lang
}

/// Sets the language of the whole program instead of the one found from the settings.
pub fn set(lang: Lang) {
    GLOBAL.store(lang.index(), Ordering::Relaxed);
}

/// Sets the language only for the current thread, while the returned guard lives: this way
/// tests check different languages without getting in each other's way.
pub fn scoped(lang: Lang) -> Scoped {
    Scoped(LOCAL.with(|local| local.replace(Some(lang))))
}

/// The guard of `scoped`: gives the thread back its previous language.
#[must_use = "язык действует, пока жив страж"]
pub struct Scoped(Option<Lang>);

impl Drop for Scoped {
    fn drop(&mut self) {
        LOCAL.with(|local| local.set(self.0));
    }
}

/// The language from the settings: `DISP_LANG`, then the system language, then English. In
/// the unit tests of this crate it is Russian: their expectations are written in it.
fn detect() -> Lang {
    if cfg!(test) {
        return Lang::Ru;
    }
    let settings = Settings::load(&Paths::from_env().conf_file);
    let system = ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(env_nonempty)
        // `LANGUAGE` is a colon-separated list, in order of preference.
        .flat_map(|value| {
            value
                .split(':')
                .map(str::to_string)
                .collect::<Vec<_>>()
        });
    settings
        .get("DISP_LANG")
        .map(str::to_string)
        .into_iter()
        .chain(system)
        .find_map(|code| Lang::parse(&code))
        .unwrap_or_default()
}

/// A string in the interface language: `tr!("English", "Русский", "Українська")`. The format
/// arguments are as in `format!`, shared by the three strings:
/// `tr!("{n} waiting", "ждут: {n}", "чекають: {n}")`.
#[macro_export]
macro_rules! tr {
    ($en:literal, $ru:literal, $uk:literal $(,)?) => {
        match $crate::i18n::lang() {
            $crate::i18n::Lang::En => ::std::format!($en),
            $crate::i18n::Lang::Ru => ::std::format!($ru),
            $crate::i18n::Lang::Uk => ::std::format!($uk),
        }
    };
    ($en:literal, $ru:literal, $uk:literal, $($arg:tt)+) => {
        match $crate::i18n::lang() {
            $crate::i18n::Lang::En => ::std::format!($en, $($arg)+),
            $crate::i18n::Lang::Ru => ::std::format!($ru, $($arg)+),
            $crate::i18n::Lang::Uk => ::std::format!($uk, $($arg)+),
        }
    };
}

/// A fixed string in the interface language, `&'static str`: `t!("Done", "Готово", "Готово")`.
#[macro_export]
macro_rules! t {
    ($en:literal, $ru:literal, $uk:literal $(,)?) => {
        match $crate::i18n::lang() {
            $crate::i18n::Lang::En => $en,
            $crate::i18n::Lang::Ru => $ru,
            $crate::i18n::Lang::Uk => $uk,
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_with_region_and_encoding_are_understood() {
        assert_eq!(Lang::parse("ru_RU.UTF-8"), Some(Lang::Ru));
        assert_eq!(Lang::parse("uk_UA.UTF-8"), Some(Lang::Uk));
        assert_eq!(Lang::parse("ua"), Some(Lang::Uk));
        assert_eq!(Lang::parse("en-GB"), Some(Lang::En));
        assert_eq!(Lang::parse("EN"), Some(Lang::En));
        assert_eq!(Lang::parse("de_DE.UTF-8"), None);
        assert_eq!(Lang::parse("C.UTF-8"), None);
        assert_eq!(Lang::parse(""), None);
    }

    #[test]
    fn strings_follow_the_thread_language() {
        let pick = || t!("Done", "Готово", "Готово");
        let count = |n: usize| tr!("{n} waiting", "ждут: {n}", "чекають: {n}");
        {
            let _en = scoped(Lang::En);
            assert_eq!((pick(), count(2)), ("Done", "2 waiting".to_string()));
            {
                let _uk = scoped(Lang::Uk);
                assert_eq!(count(3), "чекають: 3");
            }
            assert_eq!(count(1), "1 waiting");
        }
        // Outside the guard, the language of the program applies; in the core tests it is Russian.
        assert_eq!(count(4), "ждут: 4");
    }
}
