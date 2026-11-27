macro_rules! named_values {
    ($name:ident { $($variant:ident => $code:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            pub const CODES: &'static [&'static str] = &[$($code),+];

            pub const fn code(self) -> &'static str {
                match self {
                    $(Self::$variant => $code),+
                }
            }

            pub fn from_code(code: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.code() == code)
            }
        }
    };
}

named_values!(Language { En => "en", De => "de" });
named_values!(Quality { P1080 => "1080p", P2160 => "2160p" });
named_values!(AnimeAudio { Sub => "sub", Dub => "dub" });
named_values!(Protocol { Torrent => "torrent", Usenet => "usenet" });
named_values!(Encoder { Qsv => "qsv", Software => "software" });
