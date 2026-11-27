#!/usr/bin/env bash
set -euo pipefail

guides=$1
movie_titles=$2
series_titles=$3
out=$4

work=$(mktemp -d)
key=00000000000000000000000000000001
radarr_port=17878
sonarr_port=18989
startup_seconds=300
definition_cache_seconds=6
export HOME=$work

mkdir -p "$work/radarr" "$work/sonarr" "$work/recyclarr" "$work/templates" "$out"

for service in "radarr:$radarr_port" "sonarr:$sonarr_port"; do
  name=${service%%:*}
  port=${service##*:}
  cat >"$work/$name/config.xml" <<EOF
<Config>
  <BindAddress>127.0.0.1</BindAddress>
  <Port>$port</Port>
  <ApiKey>$key</ApiKey>
  <AuthenticationMethod>External</AuthenticationMethod>
  <AuthenticationRequired>DisabledForLocalAddresses</AuthenticationRequired>
  <AnalyticsEnabled>False</AnalyticsEnabled>
  <UpdateMechanism>External</UpdateMechanism>
  <LogLevel>info</LogLevel>
</Config>
EOF
done

Radarr -nobrowser -data="$work/radarr" >"$work/radarr.log" 2>&1 &
radarr_pid=$!
Sonarr -nobrowser -data="$work/sonarr" >"$work/sonarr.log" 2>&1 &
sonarr_pid=$!
stop() {
  kill "$radarr_pid" "$sonarr_pid" 2>/dev/null || true
  wait "$radarr_pid" "$sonarr_pid" 2>/dev/null || true
  rm -rf "$work"
}
trap stop EXIT

wait_for() {
  local port=$1
  local log=$2
  for _ in $(seq 1 "$startup_seconds"); do
    if curl -sf "http://127.0.0.1:$port/ping" >/dev/null; then
      return 0
    fi
    sleep 1
  done
  echo "the service on port $port did not start" >&2
  tail -n 40 "$log" >&2
  exit 1
}
wait_for "$radarr_port" "$work/radarr.log"
wait_for "$sonarr_port" "$work/sonarr.log"

api() {
  curl -sf -G -H "X-Api-Key: $key" "http://127.0.0.1:$1$2" "${@:3}"
}

profile_ids() {
  jq -r '.trash_id' "$guides/docs/json/$1/quality-profiles/"*.json | sort
}

profile_names() {
  jq -s '[ .[].name ]' "$guides/docs/json/$1/quality-profiles/"*.json
}

cat >"$work/recyclarr/settings.yml" <<EOF
resource_providers:
  - name: pinned
    type: trash-guides
    path: $guides
    replace_default: true
  - name: none
    type: config-templates
    path: $work/templates
    replace_default: true
EOF

write_config() {
  local definition=$1
  {
    echo "radarr:"
    echo "  movie:"
    echo "    base_url: http://127.0.0.1:$radarr_port"
    echo "    api_key: $key"
    echo "    quality_definition:"
    echo "      type: $definition"
    echo "    quality_profiles:"
    profile_ids radarr | sed 's/^/      - trash_id: /'
    echo "sonarr:"
    echo "  series:"
    echo "    base_url: http://127.0.0.1:$sonarr_port"
    echo "    api_key: $key"
    echo "    quality_profiles:"
    profile_ids sonarr | sed 's/^/      - trash_id: /'
  } >"$work/recyclarr/recyclarr.yml"
}

sync() {
  write_config "$1"
  RECYCLARR_CONFIG_DIR="$work/recyclarr" NO_COLOR=1 \
    recyclarr sync --config "$work/recyclarr/recyclarr.yml" >"$work/sync.log" 2>&1 || {
    cat "$work/sync.log" >&2
    exit 1
  }
  if grep -E '\[(ERR|FTL)\]' "$work/sync.log" >&2; then
    exit 1
  fi
  sleep "$definition_cache_seconds"
}

# shellcheck disable=SC2016
profiles_filter='
  [ .[] | select(.name | IN($names[]))
  | { name, minFormatScore, cutoffFormatScore,
      language: (.language.name // null),
      items: [ .items[]
        | { name: (.name // .quality.name), allowed,
            qualities: (if (.items | length) > 0 then [ .items[].quality.name ] else [ .quality.name ] end) } ],
      sizes: [ .items[] | (if (.items | length) > 0 then .items[] else . end)
        | select(.minSize != null)
        | { quality: .quality.name, min: .minSize, preferred: .preferredSize, max: .maxSize } ],
      scores: ([ .formatItems[] | select(.score != 0) | { key: .name, value: .score } ] | from_entries) } ]
  | sort_by(.name)'

definitions_filter='
  [ .[] | { quality: .quality.name, min: .minSize, preferred: .preferredSize, max: .maxSize } ]
  | sort_by(.quality)'

check_count() {
  local expected
  expected=$(profile_ids "$1" | wc -l)
  local found
  found=$(jq length "$2")
  if [ "$expected" != "$found" ]; then
    echo "$1: expected $expected profiles, found $found" >&2
    exit 1
  fi
}

sync movie
api "$radarr_port" /api/v3/qualityprofile |
  jq --argjson names "$(profile_names radarr)" "$profiles_filter" >"$out/movie-profiles.json"
api "$sonarr_port" /api/v5/qualityprofile |
  jq --argjson names "$(profile_names sonarr)" "$profiles_filter" >"$out/series-profiles.json"
check_count radarr "$out/movie-profiles.json"
check_count sonarr "$out/series-profiles.json"
api "$radarr_port" /api/v3/qualitydefinition | jq "$definitions_filter" >"$work/movie-sizes.json"
api "$radarr_port" /api/v3/customformat | jq '[ .[].name ] | sort' >"$out/movie-formats.json"
api "$sonarr_port" /api/v5/customformat | jq '[ .[].name ] | sort' >"$out/series-formats.json"

sync anime
api "$radarr_port" /api/v3/qualitydefinition | jq "$definitions_filter" >"$work/anime-sizes.json"
jq -n --slurpfile movie "$work/movie-sizes.json" --slurpfile anime "$work/anime-sizes.json" \
  '{ movie: $movie[0], anime: $anime[0] }' >"$out/movie-sizes.json"

parse_all() {
  local port=$1
  local path=$2
  local titles=$3
  while IFS= read -r title; do
    api "$port" "$path" --data-urlencode "title=$title"
    echo
  done <"$titles"
}

parse_all "$radarr_port" /api/v3/parse "$movie_titles" |
  jq -c '{ title,
    parsed: (.parsedMovieInfo != null),
    formats: ([ .customFormats[]?.name ] | sort),
    quality: .parsedMovieInfo.quality.quality.name,
    version: .parsedMovieInfo.quality.revision.version,
    real: .parsedMovieInfo.quality.revision.real,
    languages: [ .languages[]?.name ],
    group: .parsedMovieInfo.releaseGroup }' >"$out/movie-releases.jsonl"

parse_all "$sonarr_port" /api/v5/parse "$series_titles" |
  jq -c '{ title,
    parsed: (.parsedEpisodeInfo != null),
    season_title: (.parsedEpisodeInfo.isSeasonTitle // false),
    release_type: .parsedEpisodeInfo.releaseType,
    formats: ([ .customFormats[]?.name ] | sort),
    quality: .parsedEpisodeInfo.quality.quality.name,
    version: .parsedEpisodeInfo.quality.revision.version,
    real: .parsedEpisodeInfo.quality.revision.real,
    languages: [ .languages[]?.name ],
    group: .parsedEpisodeInfo.releaseGroup }' >"$out/series-releases.jsonl"

for file in movie-releases.jsonl series-releases.jsonl; do
  if [ "$(wc -l <"$out/$file")" = 0 ]; then
    echo "$file is empty" >&2
    exit 1
  fi
done
