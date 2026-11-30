{ packages }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.crabby-streams;
  inherit (cfg.package) settings;
  hardware = settings.media.encoder != "software";
  jobserver = pkgs.callPackage ./jobserver { };
  withJobserver =
    derivation:
    derivation.overrideAttrs (previous: {
      nativeBuildInputs = (previous.nativeBuildInputs or [ ]) ++ [ jobserver ];
    });
  indexers = (settings.sources.torznab or [ ]) ++ (settings.sources.newznab or [ ]);
  indexerNames = map (indexer: "indexer-${indexer.name}") (
    lib.filter (indexer: indexer."api-key") indexers
  );
  nntpNames = [
    "torbox-nntp-username"
    "torbox-nntp-password"
  ];
  subtitleNames = {
    opensubtitles = [
      "opensubtitles-api-key"
      "opensubtitles-username"
      "opensubtitles-password"
    ];
    subdl = [ "subdl-api-key" ];
    subsource = [ "subsource-api-key" ];
  };
  enabledSubtitleNames = lib.concatLists (
    lib.mapAttrsToList (
      source: names: lib.optionals settings.subtitles.${source}.enabled names
    ) subtitleNames
  );
  required = [
    "torbox-api-key"
    "tmdb-read-token"
    "oidc-client-secret"
    "storage-key"
  ]
  ++ indexerNames
  ++ enabledSubtitleNames
  ++ lib.optionals settings.usenet."direct-streaming" nntpNames;
  optionalNames = [ "theintrodb-api-key" ];
  known = required ++ nntpNames ++ optionalNames ++ lib.concatLists (lib.attrValues subtitleNames);
  missing = lib.filter (name: !(cfg.credentials ? ${name})) required;
  unknown = lib.filter (name: !(lib.elem name known)) (lib.attrNames cfg.credentials);
  filesPerConnection = 8;
  reservedFiles = 4096;
  restartDelay = "5s";
  listenList = withJobserver (pkgs.writeText "crabby-streams-listen" (lib.concatLines cfg.listen));
  appliedListen = "/run/crabby-streams-sockets/listen";
  fontCache = withJobserver (pkgs.makeFontsCache { fontDirectories = cfg.fonts; });
  fontConfig = withJobserver (
    pkgs.writeText "crabby-streams-fonts.conf" ''
      <?xml version="1.0"?>
      <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
      <fontconfig>
        <include ignore_missing="yes">${pkgs.fontconfig.out}/etc/fonts/conf.d</include>
        ${lib.concatMapStrings (font: "<dir>${font}</dir>") cfg.fonts}
        <cachedir>${fontCache}</cachedir>
      </fontconfig>
    ''
  );
in
{
  options.services.crabby-streams = {
    enable = lib.mkEnableOption "the crabby-streams media server";

    package = lib.mkOption {
      type = lib.types.package;
      default = packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "crabby-streams.packages.\${system}.default";
      description = ''
        The package of the server. Use `package.withSettings` to give the
        build-time settings.
      '';
    };

    credentials = lib.mkOption {
      type = lib.types.attrsOf lib.types.externalPath;
      default = { };
      example = lib.literalExpression ''
        {
          torbox-api-key = "/run/secrets/torbox-api-key";
          indexer-althub = "/run/secrets/althub-api-key";
        }
      '';
      description = ''
        The secret files of the server. Each name is the fixed name of one
        secret. The service gets the files with LoadCredential. Each path
        must be an absolute path outside the Nix store.
      '';
    };

    listen = lib.mkOption {
      type = lib.types.nonEmptyListOf lib.types.str;
      default = [ settings.listen ];
      defaultText = lib.literalExpression "[ package.settings.listen ]";
      example = [
        "127.0.0.1:8096"
        "/run/crabby-streams.sock"
      ];
      description = ''
        The addresses and the Unix socket paths of the server. Systemd opens
        these sockets and keeps them open when the server restarts. When this
        option changes, a switch restarts the sockets and the server.
      '';
    };

    fonts = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [
        pkgs.noto-fonts
        pkgs.noto-fonts-cjk-sans
      ];
      defaultText = lib.literalExpression "[ pkgs.noto-fonts pkgs.noto-fonts-cjk-sans ]";
      description = "The fallback fonts for the subtitles that the server renders.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = missing == [ ];
        message = "services.crabby-streams.credentials needs ${lib.concatStringsSep ", " missing}";
      }
      {
        assertion = unknown == [ ];
        message = "services.crabby-streams.credentials has unknown names: ${lib.concatStringsSep ", " unknown}";
      }
    ];

    systemd = {
      sockets.crabby-streams = {
        description = "Sockets of the crabby-streams media server";
        wantedBy = [ "sockets.target" ];
        listenStreams = cfg.listen;
        socketConfig.FreeBind = true;
      };

      services.crabby-streams-sockets = {
        description = "Apply changed sockets of the crabby-streams media server";
        wantedBy = [ "multi-user.target" ];
        after = [ "crabby-streams.socket" ];
        path = [ pkgs.diffutils ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          RuntimeDirectory = "crabby-streams-sockets";
          RuntimeDirectoryMode = "0700";
          RuntimeDirectoryPreserve = true;
        };
        script = ''
          if [ -e ${appliedListen} ] && ! cmp -s ${listenList} ${appliedListen}; then
            systemctl --no-block restart crabby-streams.socket crabby-streams.service
          fi
          cp ${listenList} ${appliedListen}
        '';
      };

      services.crabby-streams = {
        description = "Debrid media server with a Jellyfin API";
        wantedBy = [ "multi-user.target" ];
        requires = [ "crabby-streams.socket" ];
        stopIfChanged = false;
        after = [
          "network.target"
          "crabby-streams.socket"
        ];

        environment.FONTCONFIG_FILE = fontConfig;

        serviceConfig = {
          ExecStart = lib.getExe cfg.package;
          Restart = "on-failure";
          RestartSec = restartDelay;
          DynamicUser = true;
          User = "crabby-streams";
          Group = "crabby-streams";
          StateDirectory = "crabby-streams";
          StateDirectoryMode = "0700";
          CacheDirectory = "crabby-streams";
          CacheDirectoryMode = "0700";
          LoadCredential = lib.mapAttrsToList (name: path: "${name}:${path}") cfg.credentials;
          UMask = "0077";
          LimitNOFILE = filesPerConnection * settings."max-connections" + reservedFiles;

          SupplementaryGroups = lib.optional hardware "render";
          DevicePolicy = "closed";
          DeviceAllow = lib.optional hardware "char-drm rw";
          PrivateDevices = !hardware;

          CapabilityBoundingSet = "";
          AmbientCapabilities = "";
          NoNewPrivileges = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          PrivateUsers = !hardware;
          ProtectHostname = true;
          ProtectClock = true;
          ProtectKernelTunables = true;
          ProtectKernelModules = true;
          ProtectKernelLogs = true;
          ProtectControlGroups = true;
          ProtectProc = "invisible";
          ProcSubset = "pid";
          RemoveIPC = true;
          RestrictAddressFamilies = [
            "AF_INET"
            "AF_INET6"
            "AF_UNIX"
          ];
          RestrictNamespaces = true;
          RestrictRealtime = true;
          RestrictSUIDSGID = true;
          LockPersonality = true;
          MemoryDenyWriteExecute = !hardware;
          SystemCallArchitectures = "native";
          SystemCallFilter = [
            "@system-service"
            "~@privileged"
            "~@resources"
          ];
          SystemCallErrorNumber = "EPERM";
        };
      };
    };
  };
}
