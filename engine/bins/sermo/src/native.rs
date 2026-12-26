//! Native controls use the same locale as the active wording, including older
//! corpora that predate the desktop menus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    English,
    Simplified,
    Traditional,
}

impl Language {
    pub fn from_locale(locale: &str) -> Self {
        let mut parts = locale.split(['-', '_']);
        if !parts.next().unwrap_or_default().eq_ignore_ascii_case("zh") {
            return Self::English;
        }
        for part in parts.take_while(|part| part.len() > 1) {
            match part.to_ascii_lowercase().as_str() {
                "hans" => return Self::Simplified,
                "hant" | "hk" | "tw" | "mo" => return Self::Traditional,
                _ => {}
            }
        }
        Self::Simplified
    }

    pub fn labels(self) -> Labels {
        match self {
            Self::English => Labels {
                show: "Show Sermo",
                away: "Away",
                open: "Open corpus…",
                quit: "Quit",
                corpus: "Corpus",
                folder: "Choose a folder",
                picture: "Choose an image",
            },
            Self::Simplified => Labels {
                show: "显示 Sermo",
                away: "离开",
                open: "打开语料库…",
                quit: "退出",
                corpus: "语料库",
                folder: "选择文件夹",
                picture: "选择图片",
            },
            Self::Traditional => Labels {
                show: "顯示 Sermo",
                away: "離開",
                open: "開啟語料庫…",
                quit: "結束",
                corpus: "語料庫",
                folder: "選擇資料夾",
                picture: "選擇圖片",
            },
        }
    }

    pub fn tooltip(self, unseen: u32) -> String {
        match (self, unseen) {
            (_, 0) => "Sermo".into(),
            (Self::English, n) => format!("Sermo ({n} new)"),
            (Self::Simplified, n) => format!("Sermo（{n} 条新消息）"),
            (Self::Traditional, n) => format!("Sermo（{n} 則新訊息）"),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn apple_languages(self) -> &'static str {
        match self {
            Self::English => "(en)",
            Self::Simplified => "(zh-Hans)",
            Self::Traditional => "(zh-Hant)",
        }
    }
}

pub struct Labels {
    pub show: &'static str,
    pub away: &'static str,
    pub open: &'static str,
    pub quit: &'static str,
    pub corpus: &'static str,
    pub folder: &'static str,
    pub picture: &'static str,
}

#[cfg(test)]
mod tests {
    use super::Language::{self, *};

    #[test]
    fn language_follows_the_corpus_locale_or_the_english_override() {
        for (locale, language) in [
            ("zh-CN-u-hc-h23", Simplified),
            ("zh-Hans-HK", Simplified),
            ("zh_HK", Traditional),
            ("ZH-Hant", Traditional),
            ("en", English),
            ("", English),
            ("zhx", English),
        ] {
            assert_eq!(Language::from_locale(locale), language);
        }
        assert_eq!(Simplified.labels().away, "离开");
        assert_eq!(English.labels().quit, "Quit");
        assert_eq!(Simplified.tooltip(4), "Sermo（4 条新消息）");
        assert_eq!(English.tooltip(4), "Sermo (4 new)");
        assert_eq!(Traditional.tooltip(0), "Sermo");
    }
}
