use std::hint::black_box;
use std::time::{Duration, Instant};

use crabby_parse::{
    Flavor, parse_episode_title, parse_languages, parse_movie_title, parse_quality,
    parse_release_group,
};

const ROUNDS: u32 = 20;

fn titles(data: &str) -> Vec<String> {
    data.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|record| record.get("title")?.as_str().map(str::to_owned))
        .collect()
}

fn measure<T>(name: &str, rounds: u32, titles: &[String], parse: impl Fn(&str) -> T) -> Duration {
    let started = Instant::now();
    for _ in 0..rounds {
        for title in titles {
            black_box(parse(title));
        }
    }
    let elapsed = started.elapsed();
    let count = rounds * u32::try_from(titles.len()).unwrap_or(u32::MAX);
    println!("{name:>16}: {:?} per title", elapsed / count.max(1));
    elapsed
}

fn main() {
    let movies = titles(include_str!("../tests/data/movie.jsonl"));
    let series = titles(include_str!("../tests/data/series.jsonl"));
    let rounds = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(ROUNDS);
    measure("warm up", 1, &movies, |title| {
        parse_movie_title(title, false)
    });
    measure("warm up", 1, &series, parse_episode_title);
    let total = [
        measure("movie title", rounds, &movies, |title| {
            parse_movie_title(title, false)
        }),
        measure("movie quality", rounds, &movies, |title| {
            parse_quality(Flavor::Movie, title)
        }),
        measure("movie group", rounds, &movies, |title| {
            parse_release_group(Flavor::Movie, title)
        }),
        measure("movie languages", rounds, &movies, |title| {
            parse_languages(Flavor::Movie, title)
        }),
        measure("episode title", rounds, &series, parse_episode_title),
        measure("series quality", rounds, &series, |title| {
            parse_quality(Flavor::Series, title)
        }),
        measure("series group", rounds, &series, |title| {
            parse_release_group(Flavor::Series, title)
        }),
        measure("series languages", rounds, &series, |title| {
            parse_languages(Flavor::Series, title)
        }),
    ]
    .iter()
    .sum::<Duration>();
    println!("{:>16}: {total:?}", "total");
}
