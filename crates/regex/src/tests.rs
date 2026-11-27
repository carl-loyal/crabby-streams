use crate::{Exhausted, Match, Regex};

struct Checked(Regex);

impl Checked {
    fn group_index(&self, name: &str) -> Option<usize> {
        self.0.group_index(name)
    }

    fn is_match(&self, text: &str) -> bool {
        self.0.is_match(text).expect("a search within the budget")
    }

    fn find<'r, 't>(&'r self, text: &'t str) -> Option<Match<'r, 't>> {
        self.0.find(text).expect("a search within the budget")
    }

    fn find_iter<'r, 't>(&'r self, text: &'t str) -> impl Iterator<Item = Match<'r, 't>> {
        self.0
            .find_iter(text)
            .map(|found| found.expect("a search within the budget"))
    }

    fn replace_all(&self, text: &str, replacement: &str) -> String {
        self.0
            .replace_all(text, replacement)
            .expect("a search within the budget")
    }
}

fn regex(pattern: &str) -> Checked {
    Checked(Regex::new(pattern).expect("a valid pattern"))
}

fn captures(pattern: &str, text: &str, name: &str) -> Vec<String> {
    let compiled = regex(pattern);
    let found = compiled.find(text).expect("a match");
    found
        .captures(name)
        .map(|capture| capture.as_str().to_owned())
        .collect()
}

#[test]
fn a_repeated_group_keeps_each_capture() {
    assert_eq!(
        captures(r"S(?<s>\d+)(?:E(?<e>\d+))+", "Show.S01E01E02E03.mkv", "e"),
        ["01", "02", "03"]
    );
}

#[test]
fn groups_with_the_same_name_share_the_captures() {
    let pattern = r"(?<t>a+)-(?<t>b+)";
    assert_eq!(captures(pattern, "aa-bb", "t"), ["aa", "bb"]);
    let compiled = regex(pattern);
    let found = compiled.find("aa-bb").expect("a match");
    assert_eq!(found.value("t"), "bb");
}

#[test]
fn backtracking_removes_captures() {
    let compiled = regex(r"(?:(?<a>x)y|xz)");
    let found = compiled.find("xz").expect("a match");
    assert!(!found.success("a"));
    let compiled = regex(r"(?!(?<a>q))x");
    let found = compiled.find("x").expect("a match");
    assert!(!found.success("a"));
}

#[test]
fn a_positive_lookaround_keeps_its_captures() {
    let compiled = regex(r"(?<=(?<p>\d+))x");
    let found = compiled.find("12x").expect("a match");
    assert_eq!(found.value("p"), "12");
    let compiled = regex(r"x(?=(?<n>\d+))");
    let found = compiled.find("x34").expect("a match");
    assert_eq!(found.value("n"), "34");
}

#[test]
fn a_lookbehind_can_have_any_length_and_a_reference() {
    let not_after_number = regex(r"(?<!\d{1,2}-)X");
    assert!(!not_after_number.is_match("12-X"));
    assert!(not_after_number.is_match("a-X"));
    let repeated = regex(r"(?i)-(?<g>[a-z]+)(?<!WEB-\k<g>)$");
    assert!(repeated.is_match("Movie-GRP"));
    assert!(!repeated.is_match("Movie.WEB-DL"));
    let release =
        regex(r"(?i)-(?<g>[a-z0-9]+(?<p>-[a-z0-9]+)?)(?<!(?:WEB-(?:DL|Rip)|DTS-HD)(?:\k<p>)?)$");
    assert!(release.is_match("Movie.2020.1080p.WEB-DL-GRP"));
    assert_eq!(
        release
            .find("Movie.2020.1080p.WEB-DL-GRP")
            .expect("a match")
            .value("g"),
        "GRP"
    );
    assert!(!release.is_match("Movie.2020.1080p.WEB-DL"));
}

#[test]
fn lazy_and_greedy_quantifiers_differ() {
    let compiled = regex(r"^(?<t>.+?)\d");
    let found = compiled.find("ab12").expect("a match");
    assert_eq!(found.value("t"), "ab");
    let compiled = regex(r"^(?<t>.+)\d");
    let found = compiled.find("ab12").expect("a match");
    assert_eq!(found.value("t"), "ab1");
    let compiled = regex(r"^(?<t>(?:ab)+?)(?<r>(?:ab)*)$");
    let found = compiled.find("ababab").expect("a match");
    assert_eq!(found.value("t"), "ab");
    assert_eq!(found.value("r"), "abab");
}

#[test]
fn options_apply_to_their_scope() {
    let web = regex(r"(?i)[. ](?-i:WEB)$");
    assert!(web.is_match("Movie WEB"));
    assert!(!web.is_match("Movie web"));
    let scoped = regex(r"a(?i)b|c");
    assert!(scoped.is_match("aB"));
    assert!(scoped.is_match("C"));
    assert!(!regex("abc").is_match("ABC"));
    assert!(regex("(?i)straSSe").is_match("STRASSE"));
}

#[test]
fn extended_mode_ignores_spaces_outside_classes() {
    let extended = regex("(?x) a b # a comment\n c [ ]");
    assert!(extended.is_match("abc "));
    assert!(!extended.is_match("abc"));
    assert!(regex("(?x)a +").is_match("aaa"));
}

#[test]
fn replacement_uses_numbers_and_names() {
    let date = regex(r"(?<y>\d{4})-(\d{2})");
    assert_eq!(
        date.replace_all("2020-05 and 2021-06", "$1/${y}"),
        "05/2020 and 06/2021"
    );
    assert_eq!(date.replace_all("2020-05", "$$ $& $9"), "$ 2020-05 $9");
}

#[test]
fn empty_matches_advance_one_letter() {
    assert_eq!(regex("x*").find_iter("ab").count(), 3);
    assert_eq!(regex("x*").find_iter("").count(), 1);
    let words: Vec<&str> = regex(r"\w+")
        .find_iter("a bb  ccc")
        .map(|found| found.as_str())
        .collect();
    assert_eq!(words, ["a", "bb", "ccc"]);
}

#[test]
fn line_ends_follow_dotnet() {
    assert!(regex("a$").is_match("a\n"));
    assert!(!regex(r"a\z").is_match("a\n"));
    assert!(regex(r"a\Z").is_match("a\n"));
    assert!(regex("(?m)^b").is_match("a\nb"));
    assert!(!regex("^b").is_match("a\nb"));
    assert!(!regex("a.b").is_match("a\nb"));
    assert!(regex("(?s)a.b").is_match("a\nb"));
}

#[test]
fn unicode_classes_follow_dotnet() {
    assert!(regex(r"^\w+$").is_match("Pok\u{e9}mon"));
    assert!(regex(r"^\d$").is_match("\u{663}"));
    assert!(regex(r"^\d$").is_match("\u{ff13}"));
    assert!(!regex(r"^\d$").is_match("\u{b2}"));
    assert!(!regex(r"^\w$").is_match("\u{b2}"));
    assert!(regex(r"\bword\b").is_match("a word."));
    assert!(regex("[\u{4e00}-\u{9fcc}]").is_match("\u{5b57}"));
}

#[test]
fn catastrophic_backtracking_stops() {
    let text = format!("{}b", "a".repeat(64));
    assert_eq!(regex("^(a+)+$").0.is_match(&text), Err(Exhausted));
    assert_eq!(regex("^(a|a)+$").0.is_match(&text), Err(Exhausted));
}

#[test]
fn atomic_groups_do_not_backtrack() {
    assert!(!regex("(?>a+)ab").is_match("aaab"));
    assert!(regex("(?>a+)b").is_match("aaab"));
}

#[test]
fn quantified_groups_count_iterations() {
    assert!(regex(r"^(?:ab){2}$").is_match("abab"));
    assert!(!regex(r"^(?:ab){2}$").is_match("ababab"));
    assert!(regex(r"^a{2,}$").is_match("aaa"));
    assert!(regex(r"^a{,2}$").is_match("a{,2}"));
    assert!(regex(r"^(a?){3}$").is_match("a"));
}

#[test]
fn the_group_numbers_follow_dotnet() {
    let numbered = regex(r"(?<n>a)(b)(c)");
    assert_eq!(numbered.group_index("1"), Some(1));
    assert_eq!(numbered.group_index("n"), Some(3));
    let found = numbered.find("abc").expect("a match");
    assert_eq!(found.number(1).map(|capture| capture.as_str()), Some("b"));
    assert_eq!(found.number(0).map(|capture| capture.as_str()), Some("abc"));
    assert!(regex(r"(?n)(a)(?<n>b)").group_index("1").is_some());
}

#[test]
fn bad_patterns_are_refused() {
    for pattern in [
        "(a",
        "a)",
        "[a",
        "[a-[b]]",
        r"\k<missing>",
        r"\p{L}",
        "(?(a)b)",
        "a**",
        "[z-a]",
        r"\q",
    ] {
        assert!(Regex::new(pattern).is_err(), "{pattern}");
    }
}

#[test]
fn decimal_digits_have_values() {
    assert_eq!(crate::decimal_value('7'), Some(7));
    assert_eq!(crate::decimal_value('\u{ff18}'), Some(8));
    assert_eq!(crate::decimal_value('\u{663}'), Some(3));
    assert_eq!(crate::decimal_value('a'), None);
    assert_eq!(crate::decimal_value('\u{b2}'), None);
}

#[test]
fn a_leading_any_repeat_finds_later_starts() {
    assert_eq!(
        regex(r"(.*)\1X").find("zaaX").map(|found| found.start()),
        Some(1)
    );
    assert_eq!(
        regex(r#"(?:.*(?:"|^))(?<t>b+)"#)
            .find("ab\nbb")
            .map(|found| found.start()),
        None
    );
    let quoted = regex(r#"(?:.*(?:"|^))(?<t>b+)X"#);
    let found = quoted.find("aa\"bbX").expect("a match");
    assert_eq!(found.value("t"), "bb");
    let second_line = regex(r#"(?:.*(?:"|^))(?<t>b+)X"#);
    assert_eq!(second_line.find("a\nbbX").map(|found| found.start()), None);
    assert_eq!(
        regex("(?m)(?:.*(?:\"|^))(?<t>b+)X")
            .find("a\nbbX")
            .map(|found| found.start()),
        Some(2)
    );
    assert_eq!(
        regex("(?s).*Y").find("ab\ncY").map(|found| found.start()),
        Some(0)
    );
}

#[test]
fn alternation_branches_skip_by_first_letter() {
    let compiled = regex(r"(?i)(?<a>\bfoo)|(?<b>bar)|(?<c>x?)");
    let found = compiled.find("BAR").expect("a match");
    assert!(found.success("b"));
    assert_eq!(compiled.find_iter("zz").count(), 3);
    assert!(regex(r"(?<=(?:ab|cd))e").is_match("cde"));
    assert!(regex(r"(?i)(?:\u212A)").is_match("k"));
}

#[test]
fn follow_sets_keep_atomic_and_lookaround_semantics() {
    assert!(!regex("(?>a*)ab").is_match("aaab"));
    assert!(regex("(?=a*)ab").is_match("ab"));
    assert_eq!(
        regex("^(?<t>.+?)-x").find("a-b-x").map(|found| found.end()),
        Some(5)
    );
    assert_eq!(
        regex("^(?<t>.+?)(?:-|$)")
            .find("abc")
            .expect("a match")
            .value("t"),
        "abc"
    );
    assert_eq!(
        regex("a*?b").find("aab").map(|found| found.start()),
        Some(0)
    );
    assert!(regex(r"(?<n>a+)b\k<n>").is_match("aabaa"));
    assert!(regex("(?:a|b)*?c").is_match("ababc"));
    assert!(regex("(?i)^x.*?K$").is_match("xab\u{212a}"));
}

#[test]
fn required_letters_do_not_hide_matches() {
    assert!(regex(r"a~b").is_match("xa~b"));
    assert!(!regex(r"a~b").is_match("xab"));
    assert!(regex(r"(?i)K~").is_match("\u{212a}~"));
    assert!(regex(r"(?:x|y)~").is_match("y~"));
    assert!(regex(r"(?:x|)~").is_match("~"));
    assert!(regex(r"(?=.*q)a").is_match("aq"));
    assert!(!regex(r"(?=.*q)a").is_match("a"));
    assert!(regex(r"(?<=q)a").is_match("qa"));
    assert!(regex(r"(?!q)a").is_match("a"));
    assert!(regex(r"q*a").is_match("a"));
    assert!(regex(r"(?i)[k]~").is_match("\u{212a}~"));
    assert!(regex(r"[^a]~").is_match("\u{4e00}~"));
    assert!(regex("\u{4e00}").is_match("x\u{4e00}"));
    assert!(!regex("\u{4e00}").is_match("x"));
    assert!(regex(r"\w~").is_match("\u{e9}~"));
}

#[test]
fn case_folding_follows_dotnet_en_us() {
    assert!(regex("(?i)^[a-z]+$").is_match("\u{130}"));
    assert!(regex("(?i)^i$").is_match("\u{130}"));
    assert!(!regex("(?i)^[A-Z]+$").is_match("\u{131}"));
    assert!(!regex("(?i)^[A-Z]+$").is_match("\u{17f}"));
    assert!(!regex("(?i)^s$").is_match("\u{17f}"));
    assert!(regex("(?i)^k$").is_match("\u{212a}"));
    assert!(regex("(?i)^\u{e5}$").is_match("\u{212b}"));
    assert!(regex("(?i)^\u{df}$").is_match("\u{1e9e}"));
    assert!(regex("(?i)^\u{e9}$").is_match("\u{c9}"));
    assert!(!regex("^\u{e9}$").is_match("\u{c9}"));
    assert!(!regex("(?i)^\u{10428}$").is_match("\u{10400}"));
}

#[test]
fn only_the_listed_letters_fold_into_ascii() {
    let folding: Vec<char> = crate::tables::CASE_CYCLE
        .iter()
        .filter(|(member, _)| !member.is_ascii())
        .filter(|(member, _)| crate::class::equivalents(*member).any(|letter| letter.is_ascii()))
        .map(|(member, _)| *member)
        .collect();
    assert_eq!(folding, crate::syntax::FOLDS_TO_ASCII);
}

#[test]
fn joiners_are_word_letters_only_for_boundaries() {
    assert!(!regex(r"\w").is_match("\u{200d}"));
    assert!(regex(r"\W").is_match("\u{200d}"));
    assert!(!regex(r"a\b").is_match("a\u{200d}"));
}

fn spans(pattern: &str, text: &str, group: &str) -> Vec<(usize, usize)> {
    regex(pattern)
        .find(text)
        .map(|found| {
            found
                .captures(group)
                .map(|capture| (capture.start(), capture.end()))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn an_empty_iteration_is_recorded_once_the_minimum_is_reached() {
    assert_eq!(spans("(?<g>a?)*", "b", "g"), [(0, 0)]);
    assert_eq!(spans("(?<g>a?)*", "ab", "g"), [(0, 1), (1, 1)]);
    assert_eq!(spans("(?<g>a?){2,}", "b", "g"), [(0, 0), (0, 0)]);
    assert_eq!(spans("(?<g>a?){3}", "b", "g"), [(0, 0), (0, 0), (0, 0)]);
    assert_eq!(spans("(?<g>a|b?)*c", "abc", "g"), [(0, 1), (1, 2), (2, 2)]);
    assert_eq!(spans("(?<g>a*)*?x", "bx", "g"), []);
    assert_eq!(spans("(?<g>(?=a))*a", "a", "g"), [(0, 0)]);
}

#[test]
fn dotnet_rejects_these_patterns() {
    for pattern in [
        "x{3}{2}",
        "x{3}*",
        "x{2,}?{2}",
        r"(a)\2",
        r"(a)\9",
        r"(a)(b)\3",
        r"(?<x>a)\2",
        r"(a)\1\2",
        r"(?<5>a)\4",
        r"(?<n>a)\k<m>",
    ] {
        assert!(Regex::new(pattern).is_err(), "{pattern}");
    }
    assert!(regex("x{3}?").is_match("xxx"));
    assert!(regex("x{a}{2}").is_match("x{a}}"));
    assert!(regex(r"\1(a)").find("aa").is_none());
    assert!(regex(r"(?<5>a)\5").is_match("aa"));
}

#[test]
fn deep_backtracking_stops_at_the_stack_limit() {
    let deep = regex(r"^(?:ab)*$");
    let long = "ab".repeat(200_000);
    let result = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || deep.0.is_match(&long))
        .expect("a thread")
        .join()
        .expect("no stack overflow");
    assert_eq!(result, Err(Exhausted));
    let separators = regex(r"^(?:(?:[-_\W](?<![)\[!])))*x");
    let text = format!("{}x", "- ".repeat(50_000));
    let result = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || separators.0.is_match(&text))
        .expect("a thread")
        .join()
        .expect("no stack overflow");
    assert_eq!(result, Err(Exhausted));
}

#[test]
fn moderate_depth_still_matches() {
    assert!(regex(r"^(?:ab)*$").is_match(&"ab".repeat(500)));
}

#[test]
fn a_used_step_budget_is_an_error() {
    let catastrophic = regex("^(a+)+$");
    let text = format!("{}b", "a".repeat(40));
    assert_eq!(catastrophic.0.is_match(&text), Err(Exhausted));
    assert_eq!(catastrophic.0.find_iter(&text).collect::<Vec<_>>().len(), 1);
    assert!(catastrophic.0.replace_all(&text, "x").is_err());
}

#[test]
fn letters_and_digits_follow_dotnet() {
    for letter in ['a', 'Z', '7', '\u{e9}', '\u{5b57}', '\u{661}', '\u{2c6}'] {
        assert!(crate::is_letter_or_digit(letter), "{letter:?}");
    }
    for letter in [
        '_',
        ' ',
        '\u{bd}',
        '\u{903}',
        '\u{2160}',
        '\u{300}',
        '\u{1d400}',
    ] {
        assert!(!crate::is_letter_or_digit(letter), "{letter:?}");
    }
}

fn literals(pattern: &str) -> Vec<String> {
    let syntax = crate::syntax::parse(pattern).expect("a valid pattern");
    crate::literal::required(&syntax.root)
        .iter()
        .map(|literal| String::from_utf8_lossy(literal).into_owned())
        .collect()
}

fn unfiltered(pattern: &Regex, text: &str) -> bool {
    let mut exec = crate::exec::Exec::new(text);
    pattern.scan(&mut exec, text, 0).is_some()
}

const PREFILTER_PATTERNS: [&str; 14] = [
    r"(?i:\b(AnimeKuro)\b)",
    r"(?i:\[Ari\]|-Ari\b)",
    r"(?i:\b(Anime[ .-]?Chap)\b)",
    r"(?i:(?<=\b[12]\d{3}\b.*?)(?<!repac)[^0-9]2[ .]0\b|\bStereo\b)",
    r"(?i:^(FraMeSToR)$)",
    r"(?i:(?=.*\b(Blu[-_. ]?ray|BD)\b)(?=.*\b(AVC|H[ ._-]?26[45])\b))",
    r"(?i:^(?!.*\b(REMUX|BDRip)\b).*\b(BR[-_. ]?DISK|ISO)\b)",
    r"(?i:(?<=Kelvin)\.(Show)|\b(Remux)\b)",
    r"(?i:\b(Dis[ck]|COMPLETE)\b|^$)",
    r"(?i:(ab)?cd|ef)",
    r"Exact(Case)",
    r"(?i:x(?:yz){2}w)",
    r"(?i:(?<!\bweb[ ._-]?(dl|rip)?\b.*)-(EVO)\b)",
    r"(?i:\bDV\b|\b(DoVi|Dolby[ .]?Vision)\b)",
];

const PREFILTER_TEXTS: [&str; 16] = [
    "",
    "Movie.2019.1080p.BluRay.x264-AnimeKuro",
    "[Ari] Show - 01 [1080p]",
    "Show.S01E01.Anime-Chap.1080p",
    "Show.S01E01.AnimeChap.1080p",
    "Movie.2019.1080p.WEB-DL.DDP2.0.H.264-GROUP",
    "Movie.Repack.2.0.1999",
    "framestor",
    "Show.S01.COMPLETE.BluRay.AVC-GROUP",
    "Show.S01.BR-DISK.ISO",
    "Show.S01.Remux.BR-DISK",
    "Kelvin.Show.and.REMUX",
    "\u{212a}elvin.show",
    "abcd ef ExactCase exactcase",
    "XYZYZW xyzw",
    "Movie.2020.WEB-DL.Dolby.Vision-EVO",
];

#[test]
fn the_prefilter_finds_required_literals() {
    assert_eq!(literals(r"(?i:\b(AnimeKuro)\b)"), ["animekuro"]);
    assert_eq!(literals(r"(?i:\[Ari\]|-Ari\b)"), ["[ari]", "-ari"]);
    assert_eq!(
        literals(r"(?i:\b(Anime[ .-]?Chap)\b)"),
        ["anime chap", "anime-chap", "anime.chap", "animechap"]
    );
    assert_eq!(
        literals(r"(?i:(?<=\b[12]\d{3}\b.*?)(?<!repac)[^0-9]2[ .]0\b|\bStereo\b)"),
        ["2 0", "2.0", "stereo"]
    );
    assert!(literals(r"(?i:a?b?)").is_empty());
    assert!(literals(r"(?i:\b(Dis[ck]|COMPLETE)\b|^$)").is_empty());
    assert!(literals(r"(\w+)\1").is_empty());
}

#[test]
fn the_prefilter_never_changes_a_result() {
    for pattern in PREFILTER_PATTERNS {
        let compiled = regex(pattern);
        for text in PREFILTER_TEXTS {
            let expected = unfiltered(&compiled.0, text);
            assert_eq!(compiled.is_match(text), expected, "{pattern} on {text:?}");
            let prepared = crate::Haystack::new(text);
            assert_eq!(
                compiled.0.is_match_in(&prepared),
                Ok(expected),
                "{pattern} on {text:?} with a haystack"
            );
        }
    }
}

#[test]
fn the_prefilter_ignores_non_ascii_text() {
    let compiled = regex(r"(?i:kelvin)");
    assert!(compiled.is_match("\u{212a}elvin"));
    assert!(
        compiled
            .0
            .is_match_in(&crate::Haystack::new("\u{212a}elvin"))
            .expect("a search within the budget")
    );
}

#[test]
fn only_positive_lookarounds_give_literals() {
    assert_eq!(literals(r"(?i:(?=.*\bRemux\b))"), ["remux"]);
    assert!(literals(r"(?i:(?!.*\bRemux\b))").is_empty());
    assert!(literals(r"(?i:(?<!Remux))").is_empty());
}
