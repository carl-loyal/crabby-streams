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
named_values!(SigningAlgorithm {
    Es256 => "ES256",
    Es384 => "ES384",
    Es512 => "ES512",
    Rs256 => "RS256",
    Rs384 => "RS384",
    Rs512 => "RS512",
    Ps256 => "PS256",
    Ps384 => "PS384",
    Ps512 => "PS512",
    Hs256 => "HS256",
    Hs384 => "HS384",
    Hs512 => "HS512",
});
