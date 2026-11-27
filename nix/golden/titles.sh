#!/usr/bin/env bash
set -euo pipefail

guides=$1
movie_fixtures=$2
series_fixtures=$3
out=$4

mkdir -p "$out"

groups() {
  jq -r '
    .specifications[]
    | select(.implementation == "ReleaseGroupSpecification" and (.negate | not))
    | .fields.value
    | capture("^\\^\\((?<names>[^()]*)\\)\\$$")?.names
    | split("|")[]
    | select(test("^[A-Za-z0-9][A-Za-z0-9.&-]*$"))
  ' "$guides/docs/json/$1/cf/"*.json | sort -u
}

title_groups() {
  jq -r '
    .specifications[]
    | select(.implementation == "ReleaseTitleSpecification" and (.negate | not))
    | .fields.value
    | capture("^\\\\b\\((?<name>[A-Za-z0-9-]+)\\)\\\\b$")?.name
  ' "$guides/docs/json/$1/cf/"*.json | sort -u
}

movie_library=(
  "Crabby Movie|2019|1"
  "Crabby Anime Movie|2020|8"
  "Crabby French Movie|2018|2"
  "Crabby Berlin Movie|2017|4"
)

series_library=(
  "Crabby Show|2019|1|0"
  "Crabby Anime|2020|8|2"
  "Crabby French Show|2018|2|0"
  "Crabby German Show|2017|4|0"
)

library_features=(
  German GERMAN.DL German.DL German.ML German.Subbed GerSub GERMAN.DUBBED
  German.DL.Subbed MULTi MULTi.FRENCH MULTi.VFF MULTi.VFQ MULTi.GERMAN
  FRENCH TRUEFRENCH VOSTFR VFQ Dual.Audio Dubbed ENG.DUB JA+EN JAPANESE
  ITA ENGLISH
)

services=(
  AMZN NF ATVP DSNP HBO HMAX MAX HULU PCOK PMTP STAN CRAV iT MA ROKU SHO PLAY
  CC ADN ATV AUViO RTBF DCU SALTO SYFY WKN Wakanim MyCANAL Canal+ CR FUNi
  HIDIVE VRV ABEMA
)

extra_titles=(
  "Movie.German.Title.2020.German.DL.1080p.WEB-DL.DDP5.1.H.264-GRP"
  "Movie.Title.2020.German.1080p.WEB.x264-German"
  "Movie.Title.2020.1080p.WEB.x264-Jellyfin-Plex"
  "Movie.Title.2020.German.720p.iTunesHD.h264-TVS"
  "Movie.Title.2020.1080p.WEB-DL.DDP5.1.H.264-BCORE"
  "Movie.Title.2020.1080p.WEB-DL.DDP5.1.H.264-CRiT"
)

series_extra_titles=(
  "Show.German.Title.S01E01.German.DL.1080p.WEB-DL.DDP5.1.H.264-GRP"
  "German.Show.S01E01.German.DL.1080p.WEB-DL.DDP5.1.H.264-GRP"
  "Show.Title.S01E01.German.DL.Subbed.1080p.WEB-DL.DDP5.1.H.264-GRP"
  "Show.Title.S01E01.German.DTS.DL.1080p.BluRay.x264-GRP"
)

features=(
  REPACK PROPER REAL.PROPER v2 iNTERNAL LIMITED
  IMAX IMAX.Enhanced Criterion Extended Remastered Theatrical Directors.Cut
  Hybrid Open.Matte Special.Edition 3D Upscaled AI.Upscale
  HDR HDR10 HDR10Plus HDR10+ DV DV.HDR DV.HDR10Plus HLG PQ SDR
  TrueHD.7.1.Atmos DTS-X DTS-HD.MA.7.1 DTS-ES DTS DD+.5.1 DDP5.1.Atmos
  DD.5.1 AAC.2.0 FLAC.2.0 Opus.2.0 PCM.2.0 MP3
  x264 x265 HEVC AV1 VP9 10bit
  German GERMAN.DL German.Subbed GERMAN.DUBBED MULTi FRENCH VOSTFR
  Dual.Audio Dubbed ENG.DUB JA+EN
  BluRay.REMUX UHD.BluRay WEB-DL WEBRip HDTV DVDRip BDRip BRRip
  COMPLETE Season.Pack x265.720p Scene
  DTS-HD.MA.6.1 DD.6.1 IMF.WEBRip REPACK3 PROPER3 REAL.REAL.PROPER v0 v1 v4
  Sing-Along Black.and.White Noir FastSUB VFB VFI VFQ VF2 VFF.VFQ VOF VOQ VQ
  German.ML German.AC3.DL
)

movie_bases=(
  "Movie.Title.2020.%s.1080p.WEB-DL.DDP5.1.H.264-GRP"
  "Movie.Title.2020.1080p.%s.WEB-DL.DDP5.1.H.264-GRP"
  "Movie.Title.2020.2160p.BluRay.%s.x265-GRP"
)

series_bases=(
  "Show.Title.S01E01.%s.1080p.WEB-DL.DDP5.1.H.264-GRP"
  "Show.Title.S01E01.1080p.%s.WEB-DL.DDP5.1.H.264-GRP"
  "Show.Title.S01.2160p.WEB-DL.%s.H.265-GRP"
  "[GRP] Show Title - 01 (1080p %s) [ABCD1234]"
)

movie_group_bases=(
  "Movie.Title.2020.1080p.BluRay.REMUX.AVC.DTS-HD.MA.5.1-%s"
  "Movie.Title.2020.2160p.UHD.BluRay.x265.10bit.HDR.TrueHD.7.1.Atmos-%s"
  "Movie.Title.2020.2160p.WEB-DL.DV.HDR10Plus.DDP5.1.H.265-%s"
  "Movie.Title.2020.1080p.AMZN.WEB-DL.DDP5.1.H.264-%s"
  "Movie.Title.2020.720p.BluRay.x264-%s"
)

series_group_bases=(
  "Show.Title.S01E01.1080p.AMZN.WEB-DL.DDP5.1.H.264-%s"
  "Show.Title.S01.2160p.NF.WEB-DL.DV.HDR.DDP5.1.Atmos.H.265-%s"
  "Show.Title.S01E01.1080p.BluRay.REMUX.AVC.FLAC.2.0-%s"
  "[%s] Show Title - 01 (1080p) [ABCD1234]"
  "[%s] Show Title S01 (BD 1080p HEVC FLAC) [Dual Audio]"
)

expand() {
  local list=$1
  shift
  local base
  for base in "$@"; do
    while IFS= read -r value; do
      # shellcheck disable=SC2059
      printf "$base\n" "$value"
    done <"$list"
  done
}

library_titles() {
  local flavor=$1
  shift
  local entry title year type dotted feature
  for entry in "$@"; do
    IFS='|' read -r title year _ type <<<"$entry"
    dotted=${title// /.}
    if [ "$flavor" = movie ]; then
      echo "$dotted.$year.1080p.BluRay.x264-GRP"
    else
      echo "$dotted.S01E01.1080p.BluRay.x264-GRP"
    fi
    for feature in "${library_features[@]}"; do
      if [ "$flavor" = movie ]; then
        echo "$dotted.$year.$feature.1080p.WEB-DL.DDP5.1.H.264-GRP"
      elif [ "$type" = 2 ]; then
        echo "[GRP] $title - 01 (1080p $feature) [ABCD1234]"
      else
        echo "$dotted.S01E01.$feature.1080p.WEB-DL.DDP5.1.H.264-GRP"
      fi
    done
  done
}

printf '%s\n' "${features[@]}" "${services[@]}" >"$out/features"
{
  groups radarr
  title_groups radarr
} | sort -u >"$out/movie-groups"
{
  groups sonarr
  title_groups sonarr
} | sort -u >"$out/series-groups"
printf '%s\n' "${movie_library[@]}" >"$out/movie-library"
printf '%s\n' "${series_library[@]}" >"$out/series-library"

{
  jq -r '.title' "$movie_fixtures"
  expand "$out/features" "${movie_bases[@]}"
  expand "$out/movie-groups" "${movie_group_bases[@]}"
  printf '%s\n' "${extra_titles[@]}"
  library_titles movie "${movie_library[@]}"
} | sort -u >"$out/movie-titles"

{
  jq -r '.title' "$series_fixtures"
  expand "$out/features" "${series_bases[@]}"
  expand "$out/series-groups" "${series_group_bases[@]}"
  printf '%s\n' "${series_extra_titles[@]}"
  library_titles series "${series_library[@]}"
} | sort -u >"$out/series-titles"

rm "$out/features" "$out/movie-groups" "$out/series-groups"
