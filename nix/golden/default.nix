{
  runCommand,
  radarr,
  sonarr,
  recyclarr,
  curl,
  jq,
  sqlite,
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
      sqlite
    ];
  }
  ''
    bash ${./titles.sh} ${trash} ${fixtures}/movie.jsonl ${fixtures}/series.jsonl titles
    bash ${./generate.sh} ${trash} titles $out
  ''
