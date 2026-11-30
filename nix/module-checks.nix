{
  pkgs,
  lib,
  jobserver,
  module,
  packageWithSettings,
}:
let
  baseCredentials = {
    torbox-api-key = "/run/secrets/torbox-api-key";
    tmdb-read-token = "/run/secrets/tmdb-read-token";
    oidc-client-secret = "/run/secrets/oidc-client-secret";
    storage-key = "/run/secrets/storage-key";
  };

  evaluate =
    settings: credentials:
    (import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit (pkgs.stdenv.hostPlatform) system;
      modules = [
        module
        {
          boot.loader.grub.enable = false;
          fileSystems."/" = {
            device = "none";
            fsType = "tmpfs";
          };
          system.stateVersion = lib.trivial.release;
          services.crabby-streams = {
            enable = true;
            package = packageWithSettings settings;
            inherit credentials;
          };
        }
      ];
    }).config;

  failures =
    settings: credentials:
    map (assertion: assertion.message) (
      lib.filter (assertion: !assertion.assertion) (evaluate settings credentials).assertions
    );

  refuses =
    settings: credentials: expected:
    lib.any (message: lib.hasInfix expected message) (failures settings credentials);

  storePathRefused =
    !(builtins.tryEval (
      builtins.deepSeq
        (evaluate { } (baseCredentials // { storage-key = "${pkgs.writeText "placeholder" "x"}"; }))
        .systemd.services.crabby-streams.serviceConfig.LoadCredential
        true
    )).success;

  indexerSettings = {
    sources.newznab = [
      {
        name = "althub";
        url = "https://api.althub.example.org/api";
        api-key = true;
      }
    ];
  };

  results = {
    "a valid configuration passes" = failures { } baseCredentials == [ ];
    "an indexer key is required" = refuses indexerSettings baseCredentials "indexer-althub";
    "an indexer key is accepted" =
      failures indexerSettings (baseCredentials // { indexer-althub = "/run/secrets/althub"; }) == [ ];
    "the news server login is required" = refuses {
      usenet.direct-streaming = true;
    } baseCredentials "torbox-nntp-username, torbox-nntp-password";
    "an enabled subtitle source needs its secrets" = refuses {
      subtitles.opensubtitles.enabled = true;
    } baseCredentials "opensubtitles-api-key, opensubtitles-username, opensubtitles-password";
    "an enabled subtitle source with its secret passes" =
      failures { subtitles.subdl.enabled = true; } (
        baseCredentials // { subdl-api-key = "/run/secrets/subdl"; }
      ) == [ ];
    "the optional TheIntroDB key is accepted" =
      failures { } (baseCredentials // { theintrodb-api-key = "/run/secrets/theintrodb"; }) == [ ];
    "a secret of a disabled subtitle source is accepted" =
      failures { } (baseCredentials // { subsource-api-key = "/run/secrets/subsource"; }) == [ ];
    "an unknown name is refused" = refuses { } (
      baseCredentials // { torbox-api-kye = "/run/secrets/typo"; }
    ) "unknown names: torbox-api-kye";
    "a store path is refused" = storePathRefused;
  };

  failed = lib.attrNames (lib.filterAttrs (_: passed: !passed) results);
in
pkgs.runCommand "crabby-streams-module-checks"
  {
    nativeBuildInputs = [ jobserver ];
    failed = lib.concatStringsSep "; " failed;
  }
  ''
    if [ -n "$failed" ]; then
      echo "failed module checks: $failed" >&2
      exit 1
    fi
    touch $out
  ''
