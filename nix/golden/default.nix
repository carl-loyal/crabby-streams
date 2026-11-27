{
  runCommand,
  radarr,
  sonarr,
  recyclarr,
  curl,
  jq,
  trash,
  fixtures,
}:
runCommand "crabby-golden"
  {
    nativeBuildInputs = [
      radarr
      sonarr
      recyclarr
      curl
      jq
    ];
  }
  ''
    bash ${./titles.sh} ${trash} ${fixtures}/movie.jsonl ${fixtures}/series.jsonl titles
    bash ${./generate.sh} ${trash} titles/movie-titles titles/series-titles $out
  ''
