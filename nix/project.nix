{
  lib,
  pkgs,
  craneLib,
  rustPackages,
  root,
}:
let
  jobserver = pkgs.callPackage ./jobserver { };

  withJobserver =
    derivation:
    derivation.overrideAttrs (previous: {
      nativeBuildInputs = (previous.nativeBuildInputs or [ ]) ++ [ jobserver ];
    });

  trash = withJobserver (pkgs.callPackage ./trash.nix { });

  golden = withJobserver (
    pkgs.callPackage ./golden {
      inherit trash;
      fixtures =
        lib.fileset.toSource {
          inherit root;
          fileset = root + "/crates/parse/tests/data";
        }
        + "/crates/parse/tests/data";
    }
  );

  goldenUpdate = withJobserver (
    pkgs.writeShellApplication {
      name = "crabby-golden";
      runtimeInputs = [ pkgs.coreutils ];
      text = ''
        target=crates/trash/tests/data/golden
        mkdir -p "$target"
        install -m 644 ${golden}/* "$target"/
      '';
    }
  );

  ffmpeg = pkgs.jellyfin-ffmpeg;

  ffmpegHeadersWithoutAmbiguousFormats =
    pkgs.runCommand "ffmpeg-headers-without-ambiguous-nv-formats" { nativeBuildInputs = [ jobserver ]; }
      ''
        mkdir -p $out
        cp -r ${lib.getDev ffmpeg}/include $out/include
        chmod -R u+w $out/include
        header=$out/include/libavutil/pixfmt.h
        sed -i -E '/^\s*AV_PIX_FMT_NV(15|20),/d' $header
        awk '/^\s*AV_PIX_FMT_NB/ { found = 1; exit !(previous ~ /AV_PIX_FMT_OHCODEC/) } { previous = $0 } END { exit !found }' $header
        ln -s ${lib.getLib ffmpeg}/lib $out/lib
      '';

  testFonts =
    (pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; }).overrideAttrs
      (previous: {
        nativeBuildInputs = (previous.nativeBuildInputs or [ ]) ++ [ jobserver ];
      });

  trashEnvironment = {
    CRABBY_TRASH_GUIDES = "${trash}/docs/json";
    CRABBY_TRASH_REVISION = trash.rev;
  };

  jellyfinVersion = "12.4";

  jellyfinOpenapi = withJobserver (
    pkgs.fetchurl {
      url = "https://api.jellyfin.org/openapi/stable/jellyfin-openapi-${jellyfinVersion}.json";
      hash = "sha256-AqYGSRa34I8fHY1//B+xx2I98ON4cp/Nf9NTdmhoA24=";
    }
  );

  jellyfinWeb =
    assert lib.versions.majorMinor pkgs.jellyfin-web.version == jellyfinVersion;
    pkgs.runCommand "crabby-streams-jellyfin-web" { nativeBuildInputs = [ jobserver ]; } ''
      cp -r ${pkgs.jellyfin-web}/share/jellyfin-web $out
      chmod -R u+w $out
      find $out -type f \( -name '*.js' -o -name '*.css' -o -name '*.html' -o -name '*.json' \
        -o -name '*.svg' -o -name '*.txt' -o -name '*.wasm' -o -name '*.ttf' -o -name '*.ico' \) \
        -exec gzip -9 -n {} +
    '';

  apiEnvironment = {
    CRABBY_JELLYFIN_OPENAPI = jellyfinOpenapi;
    CRABBY_JELLYFIN_WEB = jellyfinWeb;
  };

  pname = "crabby-streams";
  version = "0.1.0";

  cargoSources = craneLib.fileset.commonCargoSources root;

  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      cargoSources
      (root + "/settings.toml")
      (root + "/crates/server/helper")
      (root + "/crates/parse/tests/data")
      (root + "/crates/pipeline/tests/data")
      (root + "/crates/server/tests/data")
      (root + "/crates/subtitles/tests/data")
      (root + "/crates/trash/tests/data")
      (root + "/crates/usenet/tests/data")
    ];
  };

  defaultSettings = builtins.fromTOML (builtins.readFile (root + "/settings.toml"));

  settingsFile =
    settings:
    withJobserver (
      (pkgs.formats.toml { }).generate "crabby-streams-settings.toml" (
        lib.recursiveUpdate defaultSettings settings
      )
    );

  crateArgs =
    trashEnvironment
    // apiEnvironment
    // {
      inherit src pname version;

      strictDeps = true;

      nativeBuildInputs = [
        jobserver
        pkgs.cmake
        pkgs.git
        pkgs.perl
        pkgs.rustPlatform.bindgenHook
      ];

      buildInputs = [ ffmpeg ];

      FFMPEG_DIR = ffmpegHeadersWithoutAmbiguousFormats;

      dontUseCmakeConfigure = true;
    };

  cargoArtifacts = craneLib.buildDepsOnly (
    removeAttrs crateArgs (builtins.attrNames (trashEnvironment // apiEnvironment))
  );

  packageWithSettings =
    settings:
    craneLib.buildPackage (
      crateArgs
      // {
        inherit cargoArtifacts;

        doCheck = false;

        nativeBuildInputs = crateArgs.nativeBuildInputs ++ [ pkgs.makeBinaryWrapper ];

        postInstall = ''
          mkdir -p $out/libexec
          mv $out/bin/crabby-streams $out/libexec/crabby-streams
          makeBinaryWrapper $out/libexec/crabby-streams $out/bin/crabby-streams \
            --prefix GLIBC_TUNABLES : glibc.malloc.arena_max=2
        '';

        cargoExtraArgs = "--locked --package crabby-streams";

        passthru = {
          withSettings = packageWithSettings;
          settings = lib.recursiveUpdate defaultSettings settings;
        };

        meta = {
          description = "Debrid media server with a Jellyfin API";
          license = lib.licenses.agpl3Only;
          mainProgram = "crabby-streams";
          platforms = [ "x86_64-linux" ];
        };
      }
      // lib.optionalAttrs (settings != { }) {
        CRABBY_SETTINGS = settingsFile settings;
      }
    );

  package = packageWithSettings { };

  testAuthority =
    pkgs.runCommand "crabby-streams-test-authority"
      {
        nativeBuildInputs = [
          jobserver
          pkgs.openssl
        ];
      }
      ''
        mkdir -p $out
        openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 3650 \
          -subj /CN=crabby-streams-test -keyout $out/authority.key -out $out/authority.pem
        echo not a certificate > $out/plain.txt
        openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 3650 \
          -subj /CN=crabby-streams-second -keyout $out/second.key -out $out/second.pem
        { printf '# B\303\274ndel\n'; cat $out/authority.pem $out/second.pem; } > $out/bundle.pem
        sed 's/^M/M%/' $out/authority.pem > $out/broken.pem
      '';

  module = lib.modules.importApply ./module.nix {
    packages.${pkgs.stdenv.hostPlatform.system}.default = package;
  };

  serviceHosts = [
    "idm.example.org"
    "api.themoviedb.org"
    "image.tmdb.org"
    "raw.githubusercontent.com"
    "seadex.moe"
    "api.torbox.app"
    "search-api.torbox.app"
    "torrentio.strem.fun"
    "api.theintrodb.org"
  ];

  vmPackage = packageWithSettings {
    tls.extra-roots = [ "${testAuthority}/authority.pem" ];
    media.encoder = "software";
  };

  vmTest = import ./vm-test.nix {
    inherit
      pkgs
      jobserver
      testAuthority
      module
      ;
    hosts = serviceHosts;
    package = vmPackage;
    secrets = {
      torbox-api-key = "vm-test-torbox-key-7f3a";
      tmdb-read-token = "vm-test-tmdb-token-91c2";
      oidc-client-secret = "vm-test-oidc-secret-4b8e";
      storage-key = "vm-test-storage-key-d05f-0123456789abcdef";
    };
  };

  webTest = import ./vm-web.nix {
    inherit
      pkgs
      jobserver
      testAuthority
      module
      ;
    hosts = serviceHosts;
    package = vmPackage;
    secrets = {
      torbox-api-key = "web-test-torbox-key-3e1c";
      tmdb-read-token = "web-test-tmdb-token-77d0";
      oidc-client-secret = "web-test-oidc-secret-a9f2";
      storage-key = "web-test-storage-key-5b6e-0123456789abcdef";
    };
  };

  invalidSetting = "invalid build setting";

  settingsRefusal = name: settings: message: {
    inherit name message;
    settings = settingsFile settings;
    guides = trashEnvironment.CRABBY_TRASH_GUIDES;
    crate = "crabby-config";
  };

  trashRefusal = name: edit: message: {
    inherit name message;
    settings = "";
    guides = pkgs.runCommand "crabby-streams-trash-${name}" { nativeBuildInputs = [ jobserver ]; } ''
      cp -r ${trash}/docs/json $out
      chmod -R u+w $out
      ${edit}
    '';
    crate = "crabby-trash";
  };

  trashEdit = file: filter: ''
    ${pkgs.jq}/bin/jq '${filter}' $out/${file} > edited.json
    mv edited.json $out/${file}
  '';

  refusalCases = [
    (settingsRefusal "extra-root" {
      tls.extra-roots = [ "${testAuthority}/plain.txt" ];
    } "has no valid PEM certificate")
    (settingsRefusal "broken-extra-root" {
      tls.extra-roots = [ "${testAuthority}/broken.pem" ];
    } "has no valid PEM certificate")
    (settingsRefusal "addon-configuration" {
      sources.stremio = [
        {
          name = "configured";
          url = "https://torrentio.strem.fun/torbox%3Dabc";
        }
      ];
    } invalidSetting)
    (settingsRefusal "zero-indexer-requests" {
      sources.newznab = [
        {
          name = "limited";
          url = "https://indexer.example.org/api";
          api-key = true;
          concurrent-requests = 0;
        }
      ];
    } "sources.newznab.concurrent-requests: must be from 1 to 64")
    (settingsRefusal "torbox-subtitle-source" {
      subtitles.gestdown.url = "https://api.torbox.app/subtitles";
    } "subtitles.gestdown.url: \"api.torbox.app\" is a TorBox host")
    (settingsRefusal "zero-subtitle-requests" {
      subtitles.tsukihime.requests-per-second = 0;
    } "subtitles.tsukihime.requests-per-second: must be from 1 to 100")
    (settingsRefusal "plain-subtitle-source" {
      subtitles.subdl.url = "http://api.subdl.com/api/v1";
    } "subtitles.subdl.url: must use https")
    (settingsRefusal "plain-subtitle-storage" {
      subtitles.tsukihime.storage-url = "http://storage.tsukihime.org";
    } "subtitles.tsukihime.storage-url: must use https")
    (settingsRefusal "torbox-subtitle-storage" {
      subtitles.tsukihime.storage-url = "https://api.torbox.app/storage";
    } "subtitles.tsukihime.storage-url: \"api.torbox.app\" is a TorBox host")
    (settingsRefusal "public-torbox-domain" {
      torbox.domain = "replica.example.org";
    } "torbox.domain: must be torbox.app or a subdomain of localhost")
    (settingsRefusal "credential-host-outside-domain"
      {
        torbox.domain = "torbox.replica.localhost";
      }
      "torbox.credential-hosts: \"api.torbox.app\" must be torbox.replica.localhost or a subdomain of it"
    )
    (settingsRefusal "torbox-host-with-replica-domain" {
      torbox = {
        domain = "torbox.replica.localhost";
        api-url = "https://api.torbox.replica.localhost/v1/api";
        search-url = "https://search-api.torbox.replica.localhost";
        credential-hosts = [
          "api.torbox.replica.localhost"
          "search-api.torbox.replica.localhost"
          "nntp.torbox.replica.localhost"
        ];
      };
      usenet.nntp-host = "nntp.torbox.replica.localhost";
      subtitles.gestdown.url = "https://api.torbox.app/subtitles";
    } "subtitles.gestdown.url: \"api.torbox.app\" is a TorBox host")
    (settingsRefusal "torbox-domain-address" {
      torbox.domain = "127.0.0.1";
    } "torbox.domain: \"127.0.0.1\" must be a lowercase host name, not an address")
    (settingsRefusal "storage-for-other-source" {
      subtitles.gestdown.storage-url = "https://storage.example.org";
    } "subtitles.gestdown.storage-url: is only for tsukihime")
    (settingsRefusal "large-minimum-subtitle-score" {
      subtitles.minimum-score-movie = 101;
    } "subtitles.minimum-score-movie: must be from 0 to 100")
    (settingsRefusal "large-cached-score" {
      trash.cached-score = 100001;
    } "trash.cached-score: must be from 0 to 100000")
    (settingsRefusal "torbox-addon" {
      sources.stremio = [
        {
          name = "dotted";
          url = "https://stremio.torbox.app./manifest.json";
        }
      ];
    } invalidSetting)
    (settingsRefusal "credential-host-pattern" {
      torbox.credential-hosts = [
        "api.torbox.app"
        "search-api.torbox.app"
        "news.torbox.app"
        "*.torbox.app"
      ];
    } invalidSetting)
    (settingsRefusal "search-on-api-host" {
      torbox.search-url = "https://api.torbox.app/search";
    } "must have a host other than the host of torbox.api-url")
    (settingsRefusal "browser-user-agent" {
      user-agents.indexer-manager = "Mozilla/5.0 (X11; Linux x86_64)";
    } "must start with the product name, a slash and a version of numbers and dots")
    (settingsRefusal "unknown-profile" {
      trash.profiles.movie.en-1080p = "missing-profile";
    } invalidSetting)
    (settingsRefusal "german-profile-for-english" {
      trash.profiles.movie.en-1080p = "german-hd-bluray-web";
    } invalidSetting)
    (settingsRefusal "relative-socket" {
      listen = "run/crabby-streams.sock";
    } "or the absolute path of a Unix socket with at most 107 bytes")
    (settingsRefusal "socket-parent" {
      listen = "/run/../crabby-streams.sock";
    } "or the absolute path of a Unix socket with at most 107 bytes")
    (settingsRefusal "anime-profile-for-series" {
      trash.profiles.series.en-1080p = "anime-remux-1080p";
    } invalidSetting)
    (settingsRefusal "unknown-signing-algorithm" {
      oidc.signing-algorithms = [ "EdDSA" ];
    } "oidc.signing-algorithms: must be one of")
    (settingsRefusal "no-signing-algorithm" {
      oidc.signing-algorithms = [ ];
    } "oidc.signing-algorithms: must not be empty")
    (trashRefusal "unknown-condition"
      "sed -i 's/ResolutionSpecification/YearSpecification/' $out/radarr/cf/x265-hd.json"
      "unknown condition type YearSpecification"
    )
    (trashRefusal "bad-expression" "sed -i 's/HEVC(/HEVC((/' $out/sonarr/cf/x265-hd.json"
      "the regular expression does not compile"
    )
    (trashRefusal "unbalanced-expression"
      (trashEdit "radarr/cf/x265-hd.json" ''.specifications[0].fields.value = "x265)|(HEVC"'')
      "the regular expression does not compile"
    )
    (trashRefusal "empty-expression"
      (trashEdit "radarr/cf/x265-hd.json" ''.specifications[0].fields.value = ""'')
      "the regular expression is empty"
    )
    (trashRefusal "unknown-language"
      (trashEdit "radarr/cf/german-dl.json" ''(.specifications[] | select(.implementation == "LanguageSpecification") | .fields.value) = 9999'')
      "the value 9999 is not valid"
    )
    (trashRefusal "unknown-quality"
      (trashEdit "radarr/quality-profiles/hd-bluray-web.json" ''.items[0].name = "NoSuchQuality"'')
      "names unknown quality NoSuchQuality"
    )
    (trashRefusal "duplicate-format" "cp $out/radarr/cf/x265-hd.json $out/radarr/cf/zz-duplicate.json"
      "more than one format with the id"
    )
  ];

  refusals = craneLib.mkCargoDerivation (
    crateArgs
    // {
      inherit cargoArtifacts;
      pnameSuffix = "-refusals";
      doInstallCargoArtifacts = false;
      buildPhaseCargoCommand = ''
        refuse() {
          local log="$TMPDIR/$1.log"
          if (
            if [ -n "$2" ]; then
              export CRABBY_SETTINGS="$2"
            fi
            export CRABBY_TRASH_GUIDES="$3"
            cargoWithProfile build --locked --package "$4"
          ) >"$log" 2>&1; then
            echo "the build accepted the case $1"
            return 1
          fi
          if ! grep -qF -- "$5" "$log"; then
            cat "$log"
            echo "the build refused the case $1 without the message: $5"
            return 1
          fi
          echo "the build refused the case $1"
        }
      ''
      + lib.concatMapStrings (case: ''
        refuse ${
          lib.escapeShellArgs [
            case.name
            case.settings
            case.guides
            case.crate
            case.message
          ]
        }
      '') refusalCases;
    }
  );

  lintSource = lib.fileset.toSource {
    inherit root;
    fileset = root;
  };

  documentationTools = pkgs.python3.withPackages (python: [
    python.docutils
    python.pygments
  ]);
in
{
  inherit
    package
    golden
    goldenUpdate
    module
    ;

  checks = {
    inherit package;

    vm = vmTest;

    web = webTest;

    module = import ./module-checks.nix {
      inherit
        pkgs
        lib
        jobserver
        module
        packageWithSettings
        ;
    };

    clippy = craneLib.cargoClippy (
      crateArgs
      // {
        inherit cargoArtifacts;
        cargoClippyExtraArgs = "--all-targets -- -D warnings";
      }
    );

    test = craneLib.cargoTest (
      crateArgs
      // {
        inherit cargoArtifacts;
        FONTCONFIG_FILE = testFonts;
      }
    );

    format = craneLib.cargoFmt {
      inherit src pname version;
      nativeBuildInputs = [ jobserver ];
    };

    toml-format = craneLib.taploFmt {
      inherit pname version;
      nativeBuildInputs = [ jobserver ];
      src = lib.fileset.toSource {
        inherit root;
        fileset = lib.fileset.fileFilter (file: file.hasExt "toml") root;
      };
    };

    deny = craneLib.cargoDeny (
      crateArgs
      // {
        src = lib.fileset.toSource {
          inherit root;
          fileset = lib.fileset.unions [
            cargoSources
            (root + "/deny.toml")
          ];
        };
        cargoDenyChecks = "bans licenses sources";
      }
    );

    settings-override = packageWithSettings {
      listen = "[::1]:8097";
      media.encoder = "software";
      sources.newznab = [
        {
          name = "limited";
          url = "https://indexer.example.org/api";
          api-key = true;
          spoof = true;
          happy-eyeballs = false;
          concurrent-requests = 1;
          requests-per-day = 100;
          grabs-per-day = 25;
        }
      ];
      tls.extra-roots = [
        "${testAuthority}/authority.pem"
        "${testAuthority}/bundle.pem"
      ];
    };

    inherit refusals;

    lint =
      pkgs.runCommand "crabby-streams-lint"
        {
          nativeBuildInputs = [
            jobserver
            documentationTools
            pkgs.deadnix
            pkgs.markdownlint-cli
            pkgs.mdformat
            pkgs.nixfmt
            pkgs.shellcheck
            pkgs.statix
          ];
        }
        ''
          cd ${lintSource}
          find . -name '*.nix' -exec nixfmt --check {} +
          statix check .
          deadnix --fail .
          shellcheck nix/jobserver/hook.sh
          mdformat --check --wrap 79 AGENTS.md
          markdownlint AGENTS.md
          for document in $(find . -name '*.rst'); do
            rst2pseudoxml --exit-status=1 "$document" >/dev/null
          done
          find . \( -path ./crates/parse/tests/data -o -path ./crates/pipeline/tests/data -o -path ./crates/server/tests/data -o -path ./crates/subtitles/tests/data -o -path ./crates/trash/tests/data -o -path ./crates/usenet/tests/data \) -prune -o -type f -print0 >"$TMPDIR/files"
          while IFS= read -r -d "" file; do
            status=0
            LC_ALL=C grep -qP '[^\x00-\x7F]' "$file" || status=$?
            case $status in
              0) echo "$file has characters that are not ASCII"; exit 1 ;;
              1) ;;
              *) echo "grep failed on $file"; exit 1 ;;
            esac
          done <"$TMPDIR/files"
          touch $out
        '';
  };

  devShell = craneLib.devShell (
    trashEnvironment
    // apiEnvironment
    // {
      packages = crateArgs.nativeBuildInputs ++ [
        pkgs.cargo-deny
        pkgs.taplo
      ];
      inherit (crateArgs) buildInputs FFMPEG_DIR;
      FONTCONFIG_FILE = testFonts;
      RUST_SRC_PATH = rustPackages.rustPlatform.rustLibSrc;
    }
  );
}
