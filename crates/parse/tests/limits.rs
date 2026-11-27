use crabby_parse::{Flavor, parse_episode_title, parse_movie_title, parse_quality};

const WORKER_STACK: usize = 2 << 20;
const PADDING: &str = ".Some.Extra.Words";

fn on_worker<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(WORKER_STACK)
        .spawn(work)
        .expect("a thread")
        .join()
        .expect("no stack overflow")
}

fn movie_titles(title: String) -> Option<Vec<String>> {
    on_worker(move || parse_movie_title(&title, false).map(|movie| movie.titles))
}

fn series_title(title: String) -> Option<String> {
    on_worker(move || parse_episode_title(&title).map(|episode| episode.series_title))
}

fn quality_name(title: String) -> &'static str {
    on_worker(move || parse_quality(Flavor::Movie, &title).definition.name)
}

#[test]
fn separator_runs_parse_or_give_no_result() {
    for count in [1, 50] {
        let title = format!("Movie {}2019", "- ".repeat(count));
        assert_eq!(movie_titles(title), Some(vec!["Movie".to_owned()]));
        let title = format!("Show {}S01E01", "- ".repeat(count));
        assert_eq!(series_title(title).as_deref(), Some("Show"));
    }
    for count in [2_000, 50_000] {
        let title = format!("Movie {}2019", "- ".repeat(count));
        let parsed = movie_titles(title);
        assert!(matches!(parsed.as_deref(), None | Some([_])), "{parsed:?}");
        let title = format!("Show {}S01E01", "- ".repeat(count));
        let parsed = series_title(title);
        assert!(
            matches!(parsed.as_deref(), None | Some("Show")),
            "{parsed:?}"
        );
    }
}

#[test]
fn long_titles_give_the_right_quality_or_unknown() {
    let disk = |count| format!("Movie.Title.2013.BDISO{}", PADDING.repeat(count));
    let remux = |count| {
        format!(
            "This.Wonderful.Movie.1991.German.ML.1080p.BluRay.AVC-GeRMaNSCeNEGRoUP{}",
            PADDING.repeat(count)
        )
    };
    assert_eq!(quality_name(disk(20)), "BR-DISK");
    assert_eq!(quality_name(remux(60)), "Remux-1080p");
    for count in [80, 400] {
        let name = quality_name(disk(count));
        assert!(matches!(name, "BR-DISK" | "Unknown"), "{name}");
        let name = quality_name(remux(count * 3));
        assert!(matches!(name, "Remux-1080p" | "Unknown"), "{name}");
    }
    for count in [1_000, 20_000] {
        let title = format!("{}2019.1080p.BluRay.x264-GRP", "a.".repeat(count));
        let name = quality_name(title);
        assert!(matches!(name, "Bluray-1080p" | "Unknown"), "{name}");
    }
}
