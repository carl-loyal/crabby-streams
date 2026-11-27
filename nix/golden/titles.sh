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

features=(
  REPACK PROPER REAL.PROPER v2 iNTERNAL LIMITED
  IMAX IMAX.Enhanced Criterion Extended Remastered Theatrical Directors.Cut
  Hybrid Open.Matte Special.Edition 3D Upscaled AI.Upscale
  HDR HDR10 HDR10Plus HDR10+ DV DV.HDR DV.HDR10Plus HLG PQ SDR
  TrueHD.7.1.Atmos DTS-X DTS-HD.MA.7.1 DTS-ES DTS DD+.5.1 DDP5.1.Atmos
  DD.5.1 AAC.2.0 FLAC.2.0 Opus.2.0 PCM.2.0 MP3
  x264 x265 HEVC AV1 VP9 10bit
  AMZN NF ATVP DSNP HMAX MAX HULU PCOK PMTP STAN CRAV iT MA ROKU SHO
  CR FUNi HIDIVE VRV ABEMA
  German GERMAN.DL German.Subbed GERMAN.DUBBED MULTi FRENCH VOSTFR
  Dual.Audio Dubbed ENG.DUB JA+EN
  BluRay.REMUX UHD.BluRay WEB-DL WEBRip HDTV DVDRip BDRip BRRip
  COMPLETE Season.Pack x265.720p Scene
)

movie_bases=(
  "Movie.Title.2020.%s.1080p.WEB-DL.DDP5.1.H.264-GRP"
  "Movie.Title.2020.2160p.BluRay.%s.x265-GRP"
)

series_bases=(
  "Show.Title.S01E01.%s.1080p.WEB-DL.DDP5.1.H.264-GRP"
  "Show.Title.S01.2160p.WEB-DL.%s.H.265-GRP"
  "[GRP] Show Title - 01 (1080p %s) [ABCD1234]"
)

movie_group_bases=(
  "Movie.Title.2020.1080p.BluRay.REMUX.AVC.DTS-HD.MA.5.1-%s"
  "Movie.Title.2020.2160p.UHD.BluRay.x265.10bit.HDR.TrueHD.7.1.Atmos-%s"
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

printf '%s\n' "${features[@]}" >"$out/features"
groups radarr >"$out/movie-groups"
groups sonarr >"$out/series-groups"

{
  jq -r '.title' "$movie_fixtures"
  expand "$out/features" "${movie_bases[@]}"
  expand "$out/movie-groups" "${movie_group_bases[@]}"
} | sort -u >"$out/movie-titles"

{
  jq -r '.title' "$series_fixtures"
  expand "$out/features" "${series_bases[@]}"
  expand "$out/series-groups" "${series_group_bases[@]}"
} | sort -u >"$out/series-titles"

rm "$out/features" "$out/movie-groups" "$out/series-groups"
