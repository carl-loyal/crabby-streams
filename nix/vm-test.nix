{
  pkgs,
  jobserver,
  testAuthority,
  package,
  module,
  hosts,
  secrets,
}:
let
  serverCertificate =
    pkgs.runCommand "crabby-streams-vm-certificate"
      {
        nativeBuildInputs = [
          jobserver
          pkgs.openssl
        ];
        names = builtins.concatStringsSep "," (map (host: "DNS:${host}") hosts);
      }
      ''
        mkdir -p $out
        openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
          -subj /CN=crabby-streams-mock -keyout $out/server.key -out request.pem
        openssl x509 -req -in request.pem -days 3650 \
          -CA ${testAuthority}/authority.pem -CAkey ${testAuthority}/authority.key \
          -extfile <(printf 'subjectAltName=%s\nextendedKeyUsage=serverAuth\n' "$names") \
          -out $out/server.pem
      '';

  secretDirectory = "/run/crabby-streams-test-secrets";
  secretFiles = builtins.mapAttrs (name: _: "${secretDirectory}/${name}") secrets;
  secretRules = pkgs.lib.mapAttrsToList (
    name: value: "f ${secretDirectory}/${name} 0400 root root - ${value}"
  ) secrets;

  mock =
    (pkgs.writers.writePython3 "crabby-streams-mock"
      {
        flakeIgnore = [ "E501" ];
      }
      ''
        import json
        import ssl
        import sys
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        ISSUER = sys.argv[3]
        LISTED = {"id": 603, "title": "Mock", "name": "Mock", "original_language": "en", "genre_ids": [18]}
        MOVIES = {"page": 1, "results": [LISTED], "total_pages": 1, "total_results": 1}
        MAPPING = [{"type": "TV", "anidb_id": 1, "anilist_id": 10, "themoviedb_id": {"tv": 100}}]


        def answer(host, path):
            if path.endswith("/.well-known/openid-configuration"):
                return {
                    "issuer": ISSUER,
                    "authorization_endpoint": ISSUER + "/authorize",
                    "token_endpoint": ISSUER + "/token",
                    "jwks_uri": ISSUER + "/keys",
                    "response_types_supported": ["code"],
                    "id_token_signing_alg_values_supported": ["ES256"],
                }
            if host == "raw.githubusercontent.com":
                return MAPPING
            if host == "api.themoviedb.org":
                return MOVIES
            if host.endswith("torbox.app"):
                return {"success": True, "data": []}
            return {}


        class Handler(BaseHTTPRequestHandler):
            def reply(self):
                host = self.headers.get("Host", "").split(":")[0]
                body = json.dumps(answer(host, self.path.split("?")[0])).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                self.reply()

            def do_POST(self):
                length = int(self.headers.get("Content-Length", "0"))
                self.rfile.read(length)
                self.reply()


        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(sys.argv[1], sys.argv[2])
        server = ThreadingHTTPServer(("127.0.0.1", 443), Handler)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        server.serve_forever()
      ''
    ).overrideAttrs
      (previous: {
        nativeBuildInputs = (previous.nativeBuildInputs or [ ]) ++ [ jobserver ];
      });

  secretValues = builtins.attrValues secrets;
  unixSocket = "/run/crabby-streams.sock";
in
(pkgs.testers.runNixOSTest {
  name = "crabby-streams-module";

  nodes.machine = {
    imports = [ module ];

    nix.enable = false;

    networking.hosts."127.0.0.1" = hosts;

    systemd.tmpfiles.rules = [ "d ${secretDirectory} 0700 root root -" ] ++ secretRules;

    systemd.services.mock = {
      wantedBy = [ "multi-user.target" ];
      before = [ "crabby-streams.service" ];
      serviceConfig.ExecStart = "${mock} ${serverCertificate}/server.pem ${serverCertificate}/server.key ${package.settings.oidc.issuer}";
    };

    services.crabby-streams = {
      enable = true;
      inherit package;
      credentials = secretFiles;
      fonts = [ pkgs.dejavu_fonts ];
      listen = [
        "127.0.0.1:8096"
        unixSocket
      ];
    };

    specialisation.changed.configuration = {
      systemd.services.crabby-streams.environment.CRABBY_SWITCH_TEST = "1";
    };

    specialisation.moved.configuration = {
      services.crabby-streams.listen = pkgs.lib.mkForce [
        "127.0.0.1:8098"
        unixSocket
      ];
    };
  };

  testScript = ''
    import re

    machine.wait_for_unit("mock.service")
    machine.wait_for_unit("crabby-streams.service")
    machine.wait_for_open_port(8096)

    health = machine.succeed("curl -sf http://127.0.0.1:8096/health")
    assert health == "Healthy", health
    info = machine.succeed("curl -sf http://127.0.0.1:8096/System/Info/Public")
    assert "ServerName" in info, info
    over_unix = machine.succeed("curl -sf --unix-socket ${unixSocket} http://localhost/health")
    assert over_unix == "Healthy", over_unix
    machine.succeed(
        "journalctl -u crabby-streams"
        " | grep -q 'listens on the sockets from systemd: 127.0.0.1:8096, ${unixSocket}'"
    )

    machine.wait_until_succeeds(
        "journalctl -u crabby-streams | grep -q 'the anime mapping has 1 entries'"
    )
    machine.wait_until_succeeds(
        "journalctl -u crabby-streams | grep -q 'the libraries have 1 movies, 1 shows'"
    )
    machine.wait_until_succeeds(
        "journalctl -u crabby-streams"
        " | grep -q 'saved [0-9]* cached metadata entries and 2 library titles'"
    )

    user = machine.succeed("ps -o user= -C crabby-streams").strip()
    assert user not in ("", "root"), user
    machine.succeed("test -d /var/lib/private/crabby-streams")
    machine.succeed("test $(stat -c %a /var/lib/private/crabby-streams) = 700")
    machine.wait_until_succeeds(
        "journalctl -u crabby-streams | grep -q 'the image store has 0 files with 0 MB'"
    )
    machine.succeed("test $(stat -c %a /var/cache/private/crabby-streams/images) = 700")

    security = machine.succeed("systemd-analyze security crabby-streams.service")
    level = re.search(r"Overall exposure level for crabby-streams.service: ([0-9.]+)", security)
    assert level and float(level.group(1)) <= 1.5, security

    machine.succeed("systemctl restart crabby-streams.service")
    machine.wait_for_open_port(8096)
    cache = "/var/lib/private/crabby-streams/metadata-cache.json"
    machine.succeed(f"test $(stat -c %a {cache}) = 600")
    machine.succeed("test $(stat -c %a /var/lib/private/crabby-streams/anime-mapping.json) = 600")
    machine.wait_until_succeeds(
        "journalctl -u crabby-streams | grep -q 'loaded the saved anime mapping with 1 entries'"
    )
    machine.wait_until_succeeds(
        "journalctl -u crabby-streams"
        " | grep -q 'the saved anime mapping is used until the refresh in [0-9]* seconds'"
    )
    downloads = machine.succeed(
        "journalctl -u crabby-streams | grep -c 'the anime mapping has 1 entries'"
    ).strip()
    assert downloads == "1", downloads
    machine.wait_until_succeeds(
        "test $(journalctl -u crabby-streams"
        " | grep -c 'saved [0-9]* cached metadata entries and 2 library titles') -ge 2"
    )
    machine.wait_until_succeeds(
        "journalctl -u crabby-streams"
        " | grep -q 'loaded [0-9]* cached metadata entries and 2 library titles'"
    )
    machine.wait_until_succeeds(
        "journalctl -u crabby-streams"
        " | grep -q 'the saved libraries are used until the refresh in [0-9]* seconds'"
    )

    first = machine.succeed("systemctl show -P MainPID crabby-streams.service").strip()
    machine.succeed("systemctl kill -s KILL crabby-streams.service")
    machine.wait_until_succeeds(
        f"test $(systemctl show -P MainPID crabby-streams.service) -ne {first}"
        " && test $(systemctl show -P MainPID crabby-streams.service) -ne 0"
    )
    machine.wait_for_open_port(8096)
    machine.succeed("curl -sf http://127.0.0.1:8096/health")

    socket_since = "systemctl show -P ActiveEnterTimestampMonotonic crabby-streams.socket"
    before_switch = machine.succeed(socket_since).strip()
    old = machine.succeed("systemctl show -P MainPID crabby-streams.service").strip()
    machine.succeed(
        "/run/booted-system/specialisation/changed/bin/switch-to-configuration test"
    )
    machine.succeed("systemctl is-active crabby-streams.service")
    new = machine.succeed("systemctl show -P MainPID crabby-streams.service").strip()
    assert new not in ("0", old), new
    after_switch = machine.succeed(socket_since).strip()
    assert after_switch == before_switch, after_switch
    machine.succeed("curl -sf --max-time 120 --unix-socket ${unixSocket} http://localhost/health")
    machine.succeed("curl -sf --max-time 120 http://127.0.0.1:8096/health")

    machine.succeed("/run/booted-system/specialisation/moved/bin/switch-to-configuration test")
    machine.wait_until_succeeds("curl -sf --max-time 10 http://127.0.0.1:8098/health", timeout=180)
    machine.succeed("curl -sf --max-time 120 --unix-socket ${unixSocket} http://localhost/health")
    machine.fail("curl -s --max-time 5 http://127.0.0.1:8096/health")
    machine.succeed(
        "/run/booted-system/specialisation/changed/bin/switch-to-configuration test"
    )
    machine.wait_until_succeeds("curl -sf --max-time 10 http://127.0.0.1:8096/health", timeout=180)

    machine.succeed("systemctl stop crabby-streams.service")
    machine.succeed("systemctl is-active crabby-streams.socket")
    started = machine.succeed(
        "curl -sf --max-time 120 --unix-socket ${unixSocket} http://localhost/health"
    )
    assert started == "Healthy", started
    machine.succeed("systemctl is-active crabby-streams.service")

    journal = machine.succeed("journalctl -b --no-pager")
    for secret in ${builtins.toJSON secretValues}:
        assert secret not in journal, "the journal has a secret"
  '';
}).overrideTestDerivation
  (previous: {
    nativeBuildInputs = (previous.nativeBuildInputs or [ ]) ++ [ jobserver ];
  })
