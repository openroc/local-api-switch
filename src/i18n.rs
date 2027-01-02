//! Bilingual (Chinese / English) user interface strings.
//!
//! The language is a process-wide setting: the tray menu, the egui window, the
//! error messages returned to clients and the log files all speak the same
//! language, and switching it takes effect immediately without a restart.
//!
//! Two macros are used throughout the crate:
//!
//! - `t!` picks one of two static strings.
//! - `tf!` does the same for a formatted string; both variants must use the
//!   same placeholders.

use std::sync::atomic::{AtomicU8, Ordering};

/// The languages the interface can be shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    /// Value stored in the configuration file.
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh",
            Lang::En => "en",
        }
    }

    /// Parse a value from the configuration file; anything unknown is Chinese.
    pub fn from_code(code: &str) -> Lang {
        if code.trim().eq_ignore_ascii_case("en") {
            Lang::En
        } else {
            Lang::Zh
        }
    }

    /// How each language names itself in the language picker.
    pub fn self_name(self) -> &'static str {
        match self {
            Lang::Zh => "中文",
            Lang::En => "English",
        }
    }
}

/// The language currently in use (`0` = Chinese, `1` = English).
static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Switch the interface language.
pub fn set_lang(lang: Lang) {
    CURRENT.store(
        match lang {
            Lang::Zh => 0,
            Lang::En => 1,
        },
        Ordering::Relaxed,
    );
}

/// The language currently in use.
pub fn lang() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::En,
        _ => Lang::Zh,
    }
}

/// Pick the string that matches the current language.
pub fn tr(zh: &'static str, en: &'static str) -> &'static str {
    match lang() {
        Lang::Zh => zh,
        Lang::En => en,
    }
}

/// Pick one of two static strings.
#[macro_export]
macro_rules! t {
    ($zh:expr, $en:expr) => {
        $crate::i18n::tr($zh, $en)
    };
}

/// Pick one of two formatted strings.
///
/// Both variants must use the same placeholders. Extra arguments are optional:
/// when they are omitted the placeholders are filled from the surrounding
/// scope (named capture such as `{port}`).
#[macro_export]
macro_rules! tf {
    ($zh:expr, $en:expr $(, $($arg:tt)*)?) => {
        if $crate::i18n::lang() == $crate::i18n::Lang::Zh {
            format!($zh $(, $($arg)*)?)
        } else {
            format!($en $(, $($arg)*)?)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_between_languages() {
        set_lang(Lang::Zh);
        assert_eq!(tr("中文", "English"), "中文");
        set_lang(Lang::En);
        assert_eq!(tr("中文", "English"), "English");
        // Leave the process in its default state for the other tests.
        set_lang(Lang::Zh);
    }

    #[test]
    fn parses_language_codes() {
        assert_eq!(Lang::from_code("en"), Lang::En);
        assert_eq!(Lang::from_code("EN"), Lang::En);
        assert_eq!(Lang::from_code("zh"), Lang::Zh);
        assert_eq!(Lang::from_code(""), Lang::Zh);
        assert_eq!(Lang::from_code("klingon"), Lang::Zh);
    }
}
