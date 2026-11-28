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
  required = [
    "torbox-api-key"
    "tmdb-read-token"
    "oidc-client-secret"
    "storage-key"
  ];
  missing = lib.filter (name: !(cfg.credentials ? ${name})) required;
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
      type = lib.types.attrsOf lib.types.path;
      default = { };
      example = lib.literalExpression ''
        {
          torbox-api-key = "/run/secrets/torbox-api-key";
          indexer-althub = "/run/secrets/althub-api-key";
        }
      '';
      description = ''
        The secret files of the server. Each name is the fixed name of one
        secret. The service gets the files with LoadCredential.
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
    ];

    systemd.services.crabby-streams = {
      description = "Debrid media server with a Jellyfin API";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];

      environment.FONTCONFIG_FILE = pkgs.makeFontsConf { fontDirectories = cfg.fonts; };

      serviceConfig = {
        ExecStart = lib.getExe cfg.package;
        Restart = "on-failure";
        DynamicUser = true;
        User = "crabby-streams";
        Group = "crabby-streams";
        StateDirectory = "crabby-streams";
        StateDirectoryMode = "0700";
        LoadCredential = lib.mapAttrsToList (name: path: "${name}:${path}") cfg.credentials;
        UMask = "0077";
        LimitNOFILE = 16384;

        SupplementaryGroups = lib.optional hardware "render";
        DevicePolicy = "closed";
        DeviceAllow = lib.optional hardware "${settings."render-node"} rw";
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
}
