use crate::pattern::{Pattern, Replace};

pub(crate) static SOURCE: Pattern = Pattern::new(
    r"(?ix)\b(?:
                                                            (?<bluray>M?Blu[-_. ]?Ray|HD[-_. ]?DVD|BD(?!$)|UHD2?BD|BDISO|BDMux|BD25|BD50|BR[-_. ]?DISK)|
                                                            (?<webdl>WEB[-_. ]?DL(?:mux)?|AmazonHD|AmazonSD|iTunesHD|MaxdomeHD|NetflixU?HD|WebHD|HBOMaxHD|DisneyHD|[. ]WEB[. ](?:[xh][ .]?26[45]|AVC|HEVC|DDP?5[. ]1)|[. ](?-i:WEB)$|(?:\d{3,4}0p)[-. ](?:Hybrid[-_. ]?)?WEB[-. ]|[-. ]WEB[-. ]\d{3,4}0p|\b\s\/\sWEB\s\/\s\b|(?:AMZN|NF|DP)[. -]WEB[. -](?!Rip))|
                                                            (?<webrip>WebRip|Web-Rip|WEBMux)|
                                                            (?<hdtv>HDTV)|
                                                            (?<bdrip>BDRip|BDLight|HD[-_. ]?DVDRip|UHDBDRip)|
                                                            (?<brrip>BRRip)|
                                                            (?<dvdr>\d?x?M?DVD-?[R59])|
                                                            (?<dvd>DVD(?!-R)|DVDRip|xvidvd)|
                                                            (?<dsr>WS[-_. ]DSR|DSR)|
                                                            (?<regional>R[0-9]{1}|REGIONAL)|
                                                            (?<scr>SCR|SCREENER|DVDSCR|DVDSCREENER)|
                                                            (?<ts>TS[-_. ]|TELESYNCH?|HD-TS|HDTS|PDVD|TSRip|HDTSRip)|
                                                            (?<tc>TC|TELECINE|HD-TC|HDTC)|
                                                            (?<cam>CAMRIP|(?:NEW)?CAM|HD-?CAM(?:Rip)?|HQCAM)|
                                                            (?<wp>WORKPRINT|WP)|
                                                            (?<pdtv>PDTV)|
                                                            (?<sdtv>SDTV)|
                                                            (?<tvrip>TVRip)
                                                            )(?:\b|$|[ .])",
);

pub(crate) static RAW_HD: Pattern = Pattern::new(r"(?i)\b(?<rawhd>RawHD|Raw[-_. ]HD)\b");

pub(crate) static BRDISK: Pattern = Pattern::new(
    r"(?i)^(?!.*\b((?<!HD[._ -]|HD)DVD|BDRip|720p|MKV|XviD|WMV|d3g|(BD)?REMUX|^(?=.*1080p)(?=.*HEVC)|[xh][-_. ]?26[45]|German.*[DM]L|((?<=\d{4}).*German.*([DM]L)?)(?=.*\b(AVC|HEVC|VC[-_. ]?1|MVC|MPEG[-_. ]?2)\b))\b)(((?=.*\b(Blu[-_. ]?ray|BD|HD[-_. ]?DVD)\b)(?=.*\b(AVC|HEVC|VC[-_. ]?1|MVC|MPEG[-_. ]?2|BDMV|ISO)\b))|^((?=.*\b(((?=.*\b((.*_)?COMPLETE.*|Dis[ck])\b)(?=.*(Blu[-_. ]?ray|HD[-_. ]?DVD)))|3D[-_. ]?BD|BR[-_. ]?DISK|Full[-_. ]?Blu[-_. ]?ray|^((?=.*((BD|UHD)[-_. ]?(25|50|66|100|ISO)))))))).*",
);

pub(crate) static PROPER: Pattern = Pattern::new(r"(?i)\b(?<proper>proper)\b");

pub(crate) static REPACK: Pattern = Pattern::new(r"(?i)\b(?<repack>repack\d?|rerip\d?)\b");

pub(crate) static VERSION: Pattern = Pattern::new(
    r"(?i)\d[-._ ]?v(?<version>\d)[-._ ]|\[v(?<version>\d)\]|repack(?<version>\d)|rerip(?<version>\d)",
);

pub(crate) static REAL: Pattern = Pattern::new(r"\b(?<real>REAL)\b");

pub(crate) static RESOLUTION: Pattern = Pattern::new(
    r"(?i)\b(?:(?<R360p>360p)|(?<R480p>480p|480i|640x480|848x480)|(?<R540p>540p)|(?<R576p>576p)|(?<R720p>720p|1280x720|960p)|(?<R1080p>1080p|1920x1080|1440p|FHD|1080i|4kto1080p)|(?<R2160p>2160p|3840x2160|4k[-_. ](?:UHD|HEVC|BD|H\.?265)|(?:UHD|HEVC|BD|H\.?265)[-_. ]4k))\b",
);

pub(crate) static ALTERNATIVE_RESOLUTION: Pattern =
    Pattern::new(r"(?i)\b(?<R2160p>UHD)\b|(?<R2160p>\[4K\])");

pub(crate) static CODEC: Pattern = Pattern::new(
    r"(?i)\b(?:(?<x264>x264)|(?<h264>h264)|(?<xvidhd>XvidHD)|(?<xvid>X-?vid)|(?<divx>divx))\b",
);

pub(crate) static OTHER_SOURCE: Pattern =
    Pattern::new(r"(?i)(?<hdtv>HD[-_. ]TV)|(?<sdtv>SD[-_. ]TV)");

pub(crate) static ANIME_BLURAY: Pattern =
    Pattern::new(r"(?i)bd(?:720|1080|2160)|(?<=[-_. (\[])bd(?=[-_. )\]])");

pub(crate) static ANIME_WEB_DL: Pattern = Pattern::new(r"(?i)\[WEB\]|[\[\(]WEB[ .]");

pub(crate) static HIGH_DEF_PDTV: Pattern = Pattern::new(r"(?i)hr[-_. ]ws");

pub(crate) static REMUX: Pattern = Pattern::new(
    r"(?i)(?:[_. \[]|\d{4}p-|\bHybrid-)(?<remux>(?:(BD|UHD)[-_. ]?)?Remux)\b|(?<remux>(?:(BD|UHD)[-_. ]?)?Remux[_. ]\d{4}p)",
);

pub(crate) static GERMAN_REMUX: Pattern = Pattern::new(
    r"(?i)((?<=\d{4}).*German.*([DM]L)?)(?=.*\b(AVC|HEVC|VC[_. -]?1|MVC|MPEG[_. -]?2))(?=.*Blu-?ray)",
);

pub(crate) static LANGUAGE: Pattern = Pattern::new(
    r"(?ix)(?:\W|_|^)(?<english>\beng\b)|
                                                                            (?<italian>\b(?:ita|italian)\b)|
                                                                            (?<german>(?:swiss)?german\b|videomann|ger[. ]dub|\bger\b)|
                                                                            (?<flemish>flemish)|
                                                                            (?<bulgarian>bgaudio)|
                                                                            (?<romanian>rodubbed)|
                                                                            (?<brazilian>\b(dublado|pt-BR)\b)|
                                                                            (?<greek>greek)|
                                                                            (?<french>\b(?:FR|VO|VF|VFF|VFQ|VFI|VF2|TRUEFRENCH|FRENCH|FRE|FRA)\b)|
                                                                            (?<russian>\b(?:rus|ru)\b)|
                                                                            (?<hungarian>\b(?:HUNDUB|HUN)\b)|
                                                                            (?<hebrew>\b(?:HebDub|HebDubbed)\b)|
                                                                            (?<polish>\b(?:PL\W?DUB|DUB\W?PL|LEK\W?PL|PL\W?LEK)\b)|
                                                                            (?<chinese>\[(?:CH[ST]|BIG5|GB)\]|\u7B80|\u7E41|\u5B57\u5E55)|
                                                                            (?<ukrainian>(?:(?:\dx)?UKR))|
                                                                            (?<spanish>\b(?:espa\u00F1ol|castellano)\b)|
                                                                            (?<catalan>\b(?:catalan?|catal\u00E1n|catal\u00E0)\b)|
                                                                            (?<latvian>\b(?:lat|lav|lv)\b)|
                                                                            (?<telugu>\btel\b)|
                                                                            (?<vietnamese>\bVIE\b)|
                                                                            (?<japanese>\bJAP\b)|
                                                                            (?<korean>\bKOR\b)|
                                                                            (?<urdu>\burdu\b)|
                                                                            (?<romansh>\b(?:romansh|rumantsch|romansch)\b)|
                                                                            (?<mongolian>\b(?:mongolian|khalkha)\b)|
                                                                            (?<georgian>\b(?:georgian|geo|ka|kat)\b)|
                                                                            (?<irish>\b(?:irish|gaeilge)\b)|
                                                                            (?<original>\b(?:orig|original)\b)",
);

pub(crate) static CASE_SENSITIVE_LANGUAGE: Pattern = Pattern::new(
    r"(?x)(?:(?i)(?<!SUB[\W|_|^]))(?:(?<english>\bEN\b)|
                                                                                                          (?<lithuanian>\bLT\b)|
                                                                                                          (?<czech>\bCZ\b)|
                                                                                                          (?<polish>\bPL\b)|
                                                                                                          (?<bulgarian>\bBG\b)|
                                                                                                          (?<slovak>\bSK\b)|
                                                                                                          (?<german>\bDE\b)|
                                                                                                          (?<spanish>\b(?<!DTS[._ -])ES\b))(?:(?i)(?![\W|_|^]SUB))",
);

pub(crate) static GERMAN_DUAL_LANGUAGE: Pattern = Pattern::new(r"(?i)(?<!WEB[-_. ]?)\bDL\b");

pub(crate) static GERMAN_MULTI_LANGUAGE: Pattern = Pattern::new(r"(?i)\bML\b");

pub(crate) static RELEASE_GROUP: Pattern = Pattern::new(
    r"(?i)-(?<releasegroup>[a-z0-9]+(?<part2>-[a-z0-9]+)?(?!.+?(?:480p|576p|720p|1080p|2160p)))(?<!(?:WEB-(DL|Rip)|Blu-Ray|480p|576p|720p|1080p|2160p|DTS-HD|DTS-X|DTS-MA|DTS-ES|-ES|-EN|-CAT|-ENG|-JAP|-GER|-FRA|-FRE|-ITA|-HDRip|\d{1,2}-bit|[ ._]\d{4}-\d{2}|-\d{2}|tmdb(id)?-(?<tmdbid>\d+)|(?<imdbid>tt\d{7,8}))(?:\k<part2>)?)(?:\b|[-._ ]|$)|[-._ ]\[(?<releasegroup>[a-z0-9]+)\]$",
);

pub(crate) static INVALID_RELEASE_GROUP: Pattern = Pattern::new(r"(?i)^([se]\d+|[0-9a-f]{8})$");

pub(crate) static ANIME_RELEASE_GROUP: Pattern =
    Pattern::new(r"(?i)^(?:\[(?<subgroup>(?!\s).+?(?<!\s))\](?:_|-|\s|\.)?)");

pub(crate) static EXCEPTION_RELEASE_GROUP_EXACT: Pattern = Pattern::new(
    r"(?i)\b(?<releasegroup>KRaLiMaRKo|E\.N\.D|D\-Z0N3|Koten_Gars|BluDragon|Z\u00D8NEHD|HQMUX|VARYG|YIFY|YTS(.(MX|LT|AG))?|TMd|Eml HDTeam|LMain|DarQ|BEN THE MEN|TAoE|QxR|126811)\b",
);

pub(crate) static EXCEPTION_RELEASE_GROUP: Pattern = Pattern::new(
    r"(?i)(?<=[._ \[])(?<releasegroup>(Silence|afm72|Panda|Ghost|MONOLITH|Tigole|Joy|ImE|UTR|t3nzin|Anime Time|Project Angel|Hakata Ramen|HONE|GiLG|Vyndros|SEV|Garshasp|Kappa|Natty|RCVR|SAMPA|YOGI|r00t|EDGE2020|RZeroX|FreetheFish|Anna|Bandi|Qman|theincognito|HDO|DusIctv|DHD|CtrlHD|-ZR-|ADC|XZVN|RH|Kametsu|Celdra)(?=\]|\)))",
);

pub(crate) static CLEAN_RELEASE_GROUP: Replace = Replace::new(
    r"(?i)(-(RP|1|NZBGeek|Obfuscated|Obfuscation|Scrambled|sample|Pre|postbot|xpost|Rakuv[a-z0-9]*|WhiteRev|BUYMORE|AsRequested|AlternativeToRequested|GEROV|Z0iDS3N|Chamele0n|4P|4Planet|AlteZachen|RePACKPOST))+$",
    r"",
);

pub(crate) static WEBSITE_PREFIX: Replace = Replace::new(
    r"(?i)^(?:(?:\[|\()\s*)?(?:www\.)?[-a-z0-9-]{1,256}\.(?<!Naruto-Kun\.)(?:[a-z]{2,6}\.[a-z]{2,6}|xn--[a-z0-9-]{4,}|[a-z]{2,})\b(?:\s*(?:\]|\))|[ -]{2,})[ -]*",
    r"",
);

pub(crate) static WEBSITE_POSTFIX: Replace = Replace::new(
    r"(?i)(?:\[\s*)?(?:www\.)?[-a-z0-9-]{1,256}\.(?:xn--[a-z0-9-]{4,}|[a-z]{2,6})\b(?:\s*\])$",
    r"",
);

pub(crate) static CLEAN_TORRENT_SUFFIX: Replace =
    Replace::new(r"(?i)\[(?:ettv|rartv|rarbg|cttv|publichd)\]$", r"");

pub(crate) static FILE_EXTENSION: Pattern = Pattern::new(r"(?i)\.[a-z0-9]{2,4}$");

pub(crate) static REPORT_MOVIE_TITLE: [Pattern; 11] = [
    Pattern::new(
        r"(?i)^(?:\[(?<subgroup>.+?)\][-_. ]?)(?<title>(?![(\[]).+?)\s*\((?<year>(1(8|9)|20)\d{2})\).*?(?<hash>\[\w{8}\])?(?:$|\.)",
    ),
    Pattern::new(
        r"(?i)^(?:\[(?<subgroup>.+?)\][-_. ]?)(?<title>(?![(\[]).+?)?(?:(?:[-_\W](?<![)\[!]))*(?<year>(1(8|9)|20)\d{2}(?!p|i|x|\d+|\]|\W\d+)))+.*?(?<hash>\[\w{8}\])?(?:$|\.)",
    ),
    Pattern::new(
        r"(?i)^(?:\[(?<subgroup>.+?)\][-_. ]?)(?<title>(?![(\[]).+?)((v)(?:\d{1,2})(?:([-_. ])))(\[.*)?(?:[\[(][^])])?.*?(?<hash>\[\w{8}\])(?:$|\.)",
    ),
    Pattern::new(
        r"(?i)^(?:\[(?<subgroup>.+?)\][-_. ]?)(?<title>(?![(\[]).+?)(\[.*).*?(?<hash>\[\w{8}\])(?:$|\.)",
    ),
    Pattern::new(
        r"(?i)^(?:\[(?<subgroup>.+?)\][-_. ]?)(?<title>(?![(\[]).+)(?:[\[(][^])]).*?(?<hash>\[\w{8}\])(?:$|\.)",
    ),
    Pattern::new(
        r"(?i)^(?<title>(?![(\[]).+?)((\W|_))(\(?\b(?<edition>(((Recut.|Extended.|Ultimate.)?(Director.?s|Collector.?s|Theatrical|Ultimate|Extended|Despecialized|(Special|Rouge|Final|Assembly|Imperial|Diamond|Signature|Hunter|Rekall)(?=(.(Cut|Edition|Version)))|\d{2,3}(th)?.Anniversary)(?:.(Cut|Edition|Version))?(.(Extended|Uncensored|Remastered|Unrated|Uncut|Open.?Matte|IMAX|Fan.?Edit))?|((Uncensored|Remastered|Unrated|Uncut|Open?.Matte|IMAX|Fan.?Edit|Restored|((2|3|4)in1))))))\b\)?.{1,3})?(?:(?<!(19|20)\d{2}.*?)(?<!(?:Good|The)[_ .-])(German|TrueFrench))(.+?)(?=((19|20)\d{2}|$))(?<year>(19|20)\d{2}(?!p|i|\d+|\]|\W\d+))?(\W+|_|$)(?!\\)",
    ),
    Pattern::new(
        r"(?i)^(?<title>(?![(\[]).+?)?(?:(?:[-_\W](?<![)\[!]))*\(?\b(?<edition>(((Recut.|Extended.|Ultimate.)?(Director.?s|Collector.?s|Theatrical|Ultimate|Extended|Despecialized|(Special|Rouge|Final|Assembly|Imperial|Diamond|Signature|Hunter|Rekall)(?=(.(Cut|Edition|Version)))|\d{2,3}(th)?.Anniversary)(?:.(Cut|Edition|Version))?(.(Extended|Uncensored|Remastered|Unrated|Uncut|Open.?Matte|IMAX|Fan.?Edit))?|((Uncensored|Remastered|Unrated|Uncut|Open?.Matte|IMAX|Fan.?Edit|Restored|((2|3|4)in1))))))\b\)?.{1,3}(?<year>(1(8|9)|20)\d{2}(?!p|i|\d+|\]|\W\d+)))+(\W+|_|$)(?!\\)",
    ),
    Pattern::new(
        r"(?i)^(?<title>(?![(\[]).+?)?(?:(?:[-_\W](?<![)\[!]))*(?<year>(1(8|9)|20)\d{2}(?!p|i|(1(8|9)|20)\d{2}|\]|\W(1(8|9)|20)\d{2})))+(\W+|_|$)(?!\\)",
    ),
    Pattern::new(
        r"(?i)^(?<title>.+?)?(?:(?:[-_\W](?<![()\[!]))*(?<year>(\[\w *\])))+(\W+|_|$)(?!\\)",
    ),
    Pattern::new(
        r"(?i)^(?<title>(?![(\[]).+?)?(?:(?:[-_\W](?<![)!]))*(?<year>(1(8|9)|20)\d{2}(?!p|i|\d+|\W\d+)))+(\W+|_|$)(?!\\)",
    ),
    Pattern::new(
        r"(?i)^(?<title>.+?)?(?:(?:[-_\W](?<![)\[!]))*(?<year>(1(8|9)|20)\d{2}(?!p|i|\d+|\]|\W\d+)))+(\W+|_|$)(?!\\)",
    ),
];

pub(crate) static REPORT_MOVIE_TITLE_FOLDER: [Pattern; 1] = [Pattern::new(
    r"^(?:(?:[-_\W](?<![)!]))*(?<year>(19|20)\d{2}(?!p|i|\d+|\W\d+)))+(\W+|_|$)(?<title>.+?)?$",
)];

pub(crate) static REJECT_HASHED_RELEASES: [Pattern; 9] = [
    Pattern::new(r"^[0-9a-zA-Z]{32}"),
    Pattern::new(r"^[a-z0-9]{24}$"),
    Pattern::new(r"^[A-Z]{11}\d{3}$"),
    Pattern::new(r"^[a-z]{12}\d{3}$"),
    Pattern::new(r"^Backup_\d{5,}S\d{2}-\d{2}$"),
    Pattern::new(r"^123$"),
    Pattern::new(r"(?i)^abc$"),
    Pattern::new(r"(?i)^abc[-_. ]xyz"),
    Pattern::new(r"(?i)^b00bs$"),
];

pub(crate) static REVERSED_TITLE: Pattern = Pattern::new(r"(?:^|[-._ ])(p027|p0801)[-._ ]");

pub(crate) static ALTERNATIVE_TITLE: Pattern = Pattern::new(r"(?i)[ ]+(?:AKA|\/)[ ]+");

pub(crate) static BRACKETED_ALTERNATIVE_TITLE: Pattern =
    Pattern::new(r"(?i)(.*) \([ ]*AKA[ ]+(.*)\)");

pub(crate) static NORMALIZE_ALTERNATIVE_TITLE: Pattern = Pattern::new(r"(?i)[ ]+(?:A\.K\.A\.)[ ]+");

pub(crate) static SIMPLE_TITLE: Replace = Replace::new(
    r"(?i)(?:(480|540|576|720|1080|2160)[ip]|[xh][\W_]?26[45]|DD\W?5\W1|[<>?*]|848x480|1280x720|1920x1080|3840x2160|4096x2160|(8|10)b(it)?|10-bit)\s*?(?![a-b0-9])",
    r"",
);

pub(crate) static SIMPLE_RELEASE_TITLE: Pattern = Pattern::new(r"(?i)\s*(?:[<>?*|])");

pub(crate) static CLEAN_QUALITY_BRACKETS: Pattern = Pattern::new(r"(?i)\[[a-z0-9 ._-]+\]$");

pub(crate) static REQUEST_INFO: Pattern = Pattern::new(r"^(?:\[.+?\])+");
