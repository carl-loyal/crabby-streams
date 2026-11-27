use crate::Regex;

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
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
    assert!(regex("^(a+)+$").find(&text).is_none());
    assert!(regex("^(a|a)+$").find(&text).is_none());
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
