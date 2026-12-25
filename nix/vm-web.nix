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
  withJobserver =
    derivation:
    derivation.overrideAttrs (previous: {
      nativeBuildInputs = (previous.nativeBuildInputs or [ ]) ++ [ jobserver ];
    });
  cdnHost = "cdn.vm-test.example.org";
  subject = "00000000-0000-4000-8000-0000000000aa";
  userName = "VM Tester";
  clientValues = "/tmp/web-client.json";
  credentialFile = withJobserver (
    pkgs.writeText "crabby-streams-web-credentials.json" (
      builtins.toJSON {
        tmdb = secrets."tmdb-read-token";
        torbox = secrets."torbox-api-key";
        oidc = secrets."oidc-client-secret";
        storage = secrets."storage-key";
      }
    )
  );
  allHosts = hosts ++ [ cdnHost ];

  serverCertificate =
    pkgs.runCommand "crabby-streams-web-certificate"
      {
        nativeBuildInputs = [
          jobserver
          pkgs.openssl
        ];
        names = builtins.concatStringsSep "," (map (host: "DNS:${host}") allHosts);
      }
      ''
        mkdir -p $out
        openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
          -subj /CN=crabby-streams-mock -keyout $out/server.key -out request.pem
        openssl x509 -req -in request.pem -days 3650 \
          -CA ${testAuthority}/authority.pem -CAkey ${testAuthority}/authority.key \
          -extfile <(printf 'subjectAltName=%s\nextendedKeyUsage=serverAuth\n' "$names") \
          -out $out/server.pem
        openssl x509 -in $out/server.pem -noout -pubkey | openssl pkey -pubin -outform der \
          | openssl dgst -sha256 -binary | openssl base64 -A > $out/server.spki
      '';

  subtitles = withJobserver (
    pkgs.writeText "crabby-streams-web-subtitles.ass" ''
      [Script Info]
      ScriptType: v4.00+
      PlayResX: 640
      PlayResY: 360

      [V4+ Styles]
      Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
      Style: Default,DejaVu Sans,56,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,2,0,2,20,20,20,1

      [Events]
      Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
      Dialogue: 0,0:00:00.00,0:01:30.00,Default,,0,0,0,,SYNTHETIC SUBTITLE
    ''
  );

  chapters = withJobserver (
    pkgs.writeText "crabby-streams-web-chapters.txt" ''
      ;FFMETADATA1
      [CHAPTER]
      TIMEBASE=1/1000
      START=0
      END=20000
      title=Opening
      [CHAPTER]
      TIMEBASE=1/1000
      START=20000
      END=90000
      title=Story
    ''
  );

  media =
    pkgs.runCommand "crabby-streams-web-media"
      {
        nativeBuildInputs = [
          jobserver
          pkgs.ffmpeg
        ];
      }
      ''
        mkdir -p $out
        ffmpeg -nostdin -loglevel error \
          -f lavfi -i color=c=0x202020:s=640x360:r=25:d=90 \
          -f lavfi -i sine=frequency=440:duration=90 \
          -i ${subtitles} -f ffmetadata -i ${chapters} \
          -map 0:v -map 1:a -map 2:s -map_chapters 3 \
          -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 50 \
          -b:v ${videoBitrate} -minrate ${videoBitrate} -maxrate ${videoBitrate} \
          -bufsize ${videoBitrate} -x264-params nal-hrd=cbr \
          -c:a aac -b:a 64k -c:s ass \
          -metadata:s:a:0 language=deu -metadata:s:s:0 language=eng \
          -disposition:s:0 default \
          $out/movie.mkv
        test "$(stat -c %s $out/movie.mkv)" -gt ${toString minimumMediaBytes}
      '';

  videoBitrate = "4M";
  minimumMediaBytes = 30000000;

  secretDirectory = "/run/crabby-streams-test-secrets";
  secretFiles = builtins.mapAttrs (name: _: "${secretDirectory}/${name}") secrets;
  secretRules = pkgs.lib.mapAttrsToList (
    name: value: "f ${secretDirectory}/${name} 0400 root root - ${value}"
  ) secrets;

  mock = withJobserver (
    pkgs.writers.writePython3 "crabby-streams-web-mock"
      {
        libraries = [ pkgs.python3Packages.cryptography ];
        flakeIgnore = [ "E501" ];
      }
      ''
        import base64
        import hashlib
        import json
        import re
        import secrets
        import ssl
        import struct
        import sys
        import time
        import urllib.parse
        import zlib
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        from cryptography.hazmat.primitives import hashes
        from cryptography.hazmat.primitives.asymmetric import ec
        from cryptography.hazmat.primitives.asymmetric.utils import decode_dss_signature

        CERTIFICATE, KEY, ISSUER, MEDIA, CDN_HOST, CREDENTIALS = sys.argv[1:7]
        CLIENT_ID = "crabby-streams"
        SUBJECT = "${subject}"
        KEY_ID = "vm-test-key"
        COORDINATE_BYTES = 32
        TOKEN_SECONDS = 300
        MOVIE = 424242
        IMDB = "tt4242424"
        TITLE = "Synthetic Signal"
        HASH = "a1" * 20
        RELEASE = "Synthetic.Signal.2024.1080p.WEB-DL.AAC2.0.H.264-CRABBY"
        MEGABYTE = 1024 * 1024
        FILE = RELEASE + ".mkv"
        TORRENT = 77
        CDN_PATH = "/movie.mkv"
        GENRE = {"id": 878, "name": "Science Fiction"}
        MAPPING = [{"type": "TV", "anidb_id": 1, "anilist_id": 10, "themoviedb_id": {"tv": 100}}]
        SEADEX_FILES = [{"name": "[Group] Show - 01.mkv", "length": 1}]
        SEADEX_RELEASE = {"infoHash": "<redacted>", "isBest": True, "dualAudio": False, "releaseGroup": "Group", "tags": [], "files": SEADEX_FILES}
        SEADEX = {"items": [{"alID": 10, "expand": {"trs": [SEADEX_RELEASE]}}]}
        EMPTY_PAGE = {"page": 1, "results": [], "total_pages": 1, "total_results": 0}
        POSTER = "/vmposter.png"
        POSTER_WIDTH = 2
        POSTER_HEIGHT = 3
        PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
        PNG_BIT_DEPTH = 8
        PNG_TRUE_COLOUR = 2
        GREY_PIXEL = b"\x80\x80\x80"
        NO_FILTER = b"\x00"
        PNG_DEFLATE = 0
        PNG_ADAPTIVE_FILTER = 0
        PNG_NO_INTERLACE = 0
        BASIC = "Basic "
        BEARER = "Bearer "
        PKCE_METHOD = "S256"
        ISSUED_NAME = "oidc-issued"
        MIN_ENCODED_LENGTH = 12
        MAX_BASE64_PADDING = 2
        ENCODED_TOKEN = re.compile("[A-Za-z0-9+/_-]{" + str(MIN_ENCODED_LENGTH) + ",}={0," + str(MAX_BASE64_PADDING) + "}")
        PATH_SEPARATOR = "/"
        BASE64_BLOCK = 4
        MAX_LOGGED_BODY = 8 * 1024

        with open(CREDENTIALS) as source:
            CREDENTIAL = json.load(source)

        with open(MEDIA, "rb") as source:
            MEDIA_BYTES = source.read()
        SIGNING = ec.generate_private_key(ec.SECP256R1())
        codes = {}
        issued = {"access": set(), "refresh": set()}
        created = []


        def png_chunk(kind, data):
            return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


        def poster():
            rows = b"".join(NO_FILTER + GREY_PIXEL * POSTER_WIDTH for _ in range(POSTER_HEIGHT))
            header = struct.pack(">IIBBBBB", POSTER_WIDTH, POSTER_HEIGHT, PNG_BIT_DEPTH, PNG_TRUE_COLOUR, PNG_DEFLATE, PNG_ADAPTIVE_FILTER, PNG_NO_INTERLACE)
            return PNG_SIGNATURE + png_chunk(b"IHDR", header) + png_chunk(b"IDAT", zlib.compress(rows)) + png_chunk(b"IEND", b"")


        POSTER_BYTES = poster()


        def basic(value):
            return BASIC + base64.b64encode(value.encode()).decode()


        def authorized(host, path, headers, query):
            given = headers.get("Authorization", "")
            if host == "api.themoviedb.org":
                return given == BEARER + CREDENTIAL["tmdb"]
            if host == "api.torbox.app":
                return given == BEARER + CREDENTIAL["torbox"] or query.get("token") == CREDENTIAL["torbox"]
            if host == "idm.example.org" and path == "/oauth2/token":
                return given == basic(CLIENT_ID + ":" + CREDENTIAL["oidc"])
            if host == "idm.example.org" and path.endswith("/userinfo"):
                return given.startswith(BEARER) and given[len(BEARER):] in issued["access"]
            return True


        def known_secrets():
            pairs = list(CREDENTIAL.items())
            pairs += [(ISSUED_NAME, value) for kind in issued.values() for value in kind]
            return sorted(pairs, key=lambda pair: -len(pair[1]))


        def candidates(text):
            for token in ENCODED_TOKEN.findall(text):
                yield token
                for part in token.split(PATH_SEPARATOR):
                    if part != token and len(part) >= MIN_ENCODED_LENGTH:
                        yield part


        def decodings(text):
            found = []
            for token in candidates(text):
                padded = token + "=" * (-len(token) % BASE64_BLOCK)
                for decode in (base64.b64decode, base64.urlsafe_b64decode):
                    try:
                        value = decode(padded).decode("utf-8")
                    except ValueError:
                        continue
                    if value and value.isprintable():
                        found.append(value)
            return found


        def challenge_of(verifier):
            return base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()


        def readable(name, value):
            if name.lower() == "authorization" and value.startswith(BASIC):
                return BASIC + base64.b64decode(value[len(BASIC):]).decode("utf-8", "replace")
            return value


        def encoded(data):
            return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


        def coordinate(number):
            return encoded(number.to_bytes(COORDINATE_BYTES, "big"))


        def public_key():
            numbers = SIGNING.public_key().public_numbers()
            return {"kty": "EC", "crv": "P-256", "use": "sig", "alg": "ES256", "kid": KEY_ID, "x": coordinate(numbers.x), "y": coordinate(numbers.y)}


        def claims():
            return {"sub": SUBJECT, "name": "${userName}", "preferred_username": "tester", "media_language": "en", "media_quality": "1080p"}


        def id_token(nonce):
            now = int(time.time())
            payload = dict(claims(), iss=ISSUER, aud=CLIENT_ID, iat=now, exp=now + TOKEN_SECONDS)
            if nonce:
                payload["nonce"] = nonce
            header = {"alg": "ES256", "kid": KEY_ID, "typ": "JWT"}
            signed = encoded(json.dumps(header).encode()) + "." + encoded(json.dumps(payload).encode())
            r, s = decode_dss_signature(SIGNING.sign(signed.encode(), ec.ECDSA(hashes.SHA256())))
            signature = r.to_bytes(COORDINATE_BYTES, "big") + s.to_bytes(COORDINATE_BYTES, "big")
            return signed + "." + encoded(signature)


        def tokens(nonce):
            access = "vm-access-" + secrets.token_hex(8)
            refresh = "vm-refresh-" + secrets.token_hex(8)
            issued["access"].add(access)
            issued["refresh"].add(refresh)
            return {"access_token": access, "token_type": "Bearer", "expires_in": TOKEN_SECONDS, "refresh_token": refresh, "id_token": id_token(nonce)}


        def entry():
            return {"id": MOVIE, "media_type": "movie", "title": TITLE, "original_title": TITLE, "overview": "A synthetic test signal.", "release_date": "2024-03-01", "genre_ids": [GENRE["id"]], "original_language": "en", "poster_path": POSTER, "backdrop_path": None, "vote_average": 7.1, "vote_count": 10, "popularity": 50.0}


        def details():
            value = entry()
            value.update({
                "runtime": 2, "status": "Released", "tagline": "A tagline.", "genres": [GENRE], "imdb_id": IMDB,
                "external_ids": {"imdb_id": IMDB}, "keywords": {"keywords": []}, "credits": {"cast": [], "crew": []},
                "release_dates": {"results": []}, "recommendations": {"results": []}, "similar": {"results": []},
                "videos": {"results": []}, "images": {"logos": [], "posters": [], "backdrops": []},
            })
            return value


        def torbox(data):
            return {"success": True, "error": None, "detail": "", "data": data}


        def torrent():
            files = [{"id": 0, "name": RELEASE + "/" + FILE, "short_name": FILE, "size": len(MEDIA_BYTES)}]
            return {"id": TORRENT, "hash": HASH, "name": RELEASE, "size": len(MEDIA_BYTES), "download_present": True, "download_finished": True, "files": files}


        def oidc(path, query, form):
            base = urllib.parse.urlparse(ISSUER).path
            if path == base + "/.well-known/openid-configuration":
                return 200, {
                    "issuer": ISSUER,
                    "authorization_endpoint": "https://idm.example.org/ui/oauth2",
                    "token_endpoint": "https://idm.example.org/oauth2/token",
                    "userinfo_endpoint": ISSUER + "/userinfo",
                    "jwks_uri": ISSUER + "/public_key.jwk",
                    "response_types_supported": ["code"],
                    "id_token_signing_alg_values_supported": ["ES256"],
                }
            if path == base + "/public_key.jwk":
                return 200, {"keys": [public_key()]}
            if path == base + "/userinfo":
                return 200, claims()
            if path == "/oauth2/token":
                if form.get("grant_type") == "authorization_code":
                    granted = codes.pop(form.get("code", ""), None)
                    if granted is None:
                        return 400, {"error": "invalid_grant"}
                    nonce, challenge, redirect = granted
                    if form.get("redirect_uri") != redirect or challenge_of(form.get("code_verifier", "")) != challenge:
                        return 400, {"error": "invalid_grant"}
                    return 200, tokens(nonce)
                if form.get("grant_type") == "refresh_token" and form.get("refresh_token") in issued["refresh"]:
                    return 200, tokens(None)
                return 400, {"error": "invalid_grant"}
            return 404, {}


        def tmdb(path, query):
            if path == "/3/movie/popular" or path.startswith("/3/search/"):
                return 200, dict(EMPTY_PAGE, results=[entry()], total_results=1)
            if path == "/3/movie/" + str(MOVIE):
                return 200, details()
            if path.startswith("/3/genre/"):
                return 200, {"genres": [GENRE]}
            if path.startswith(("/3/movie/", "/3/trending/", "/3/tv/", "/3/discover/")):
                return 200, EMPTY_PAGE
            return 404, {"success": False, "status_code": 34}


        def torbox_api(path, query):
            name = path.rsplit("/", 1)[-1]
            kind = path.rsplit("/", 2)[-2]
            if kind != "torrents":
                return 200, torbox([])
            if name == "checkcached":
                return 200, torbox([{"hash": HASH, "name": RELEASE, "size": len(MEDIA_BYTES), "files": [{"name": RELEASE + "/" + FILE, "size": len(MEDIA_BYTES)}]}])
            if name == "createtorrent":
                created.append(TORRENT)
                return 200, torbox({"torrent_id": TORRENT, "hash": HASH, "auth_id": "vm"})
            if name == "mylist":
                if "id" in query:
                    return 200, torbox(torrent())
                return 200, torbox([torrent()] if created else [])
            if name == "requestdl":
                return 200, torbox("https://" + CDN_HOST + CDN_PATH)
            return 200, torbox(None)


        def addon(path):
            if path == "/stream/movie/" + IMDB + ".json":
                title = RELEASE + "\n" + FILE + "\n\U0001F464 50 \U0001F4BE " + str(len(MEDIA_BYTES) // MEGABYTE) + " MB"
                return 200, {"streams": [{"name": "Torrentio\n1080p", "title": title, "infoHash": HASH, "fileIdx": 0, "behaviorHints": {"filename": FILE, "videoSize": len(MEDIA_BYTES)}}]}
            return 200, {"streams": []}


        def answer(host, path, query, form):
            if host == "idm.example.org":
                return oidc(path, query, form)
            if host == "api.themoviedb.org":
                return tmdb(path, query)
            if host == "api.torbox.app":
                return torbox_api(path, query)
            if host == "torrentio.strem.fun":
                return addon(path)
            if host == "raw.githubusercontent.com":
                return 200, MAPPING
            if host == "seadex.moe" and path == "/api/collections/entries/records":
                return 200, SEADEX
            return 404, {}


        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format, *args):
                pass

            def record(self, host, path, query, body):
                raw = body.decode("utf-8", "replace")
                oversized = len(body) > MAX_LOGGED_BODY
                if oversized:
                    raw = ""
                request = {
                    "method": self.command, "host": host, "target": self.path, "path": path, "query": query,
                    "headers": [[name, readable(name, value)] for name, value in self.headers.items()],
                    "body": raw, "oversized": oversized,
                }
                text = json.dumps(request)
                request["decoded"] = [urllib.parse.unquote_plus(self.path), urllib.parse.unquote_plus(raw)] + decodings(text)
                text = json.dumps(request)
                pairs = known_secrets()
                found = sorted({name for name, value in pairs if value.lower() in text.lower()})
                for token in sorted(set(candidates(text)), key=len, reverse=True):
                    if any(value.lower() in decoded.lower() for decoded in decodings(token) for _, value in pairs):
                        text = text.replace(token, "<encoded>")
                for name, value in pairs:
                    text = re.sub(re.escape(value), "<" + name + ">", text, flags=re.IGNORECASE)
                print("mock: " + json.dumps({"credentials": found, "request": json.loads(text)}), flush=True)

            def send(self, status, body, content_type="application/json", extra=None):
                self.send_response(status)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                for name, value in (extra or {}).items():
                    self.send_header(name, value)
                self.end_headers()
                if self.command != "HEAD":
                    self.wfile.write(body)

            def media(self):
                size = len(MEDIA_BYTES)
                wanted = self.headers.get("Range", "")
                if not wanted.startswith("bytes="):
                    self.send(200, MEDIA_BYTES, "video/x-matroska", {"Accept-Ranges": "bytes"})
                    return
                first, _, last = wanted[len("bytes="):].partition("-")
                start = int(first or 0)
                end = min(int(last) if last else size - 1, size - 1)
                if start >= size:
                    self.send(416, b"", "video/x-matroska", {"Content-Range": f"bytes */{size}"})
                    return
                headers = {"Accept-Ranges": "bytes", "Content-Range": f"bytes {start}-{end}/{size}"}
                self.send(206, MEDIA_BYTES[start:end + 1], "video/x-matroska", headers)

            def reply(self):
                length = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(length) if length else b""
                host = self.headers.get("Host", "").split(":")[0]
                parsed = urllib.parse.urlparse(self.path)
                query = dict(urllib.parse.parse_qsl(parsed.query))
                self.record(host, parsed.path, query, body)
                if not authorized(host, parsed.path, self.headers, query):
                    self.send(401, b"{}")
                    return
                if host == "image.tmdb.org" and parsed.path.endswith(POSTER):
                    self.send(200, POSTER_BYTES, "image/png")
                    return
                if host == CDN_HOST and parsed.path == CDN_PATH:
                    self.media()
                    return
                if host == "idm.example.org" and parsed.path == "/ui/oauth2":
                    if query.get("code_challenge_method") != PKCE_METHOD or not query.get("code_challenge"):
                        self.send(400, b"{}")
                        return
                    code = secrets.token_hex(16)
                    codes[code] = (query.get("nonce"), query["code_challenge"], query["redirect_uri"])
                    target = query["redirect_uri"] + "?" + urllib.parse.urlencode({"code": code, "state": query.get("state", "")})
                    self.send(302, b"", "text/plain", {"Location": target})
                    return
                form = {}
                if self.headers.get("Content-Type", "").startswith("application/x-www-form-urlencoded"):
                    form = dict(urllib.parse.parse_qsl(body.decode()))
                status, value = answer(host, parsed.path, query, form)
                self.send(status, json.dumps(value).encode())

            def do_GET(self):
                self.reply()

            def do_HEAD(self):
                self.reply()

            def do_POST(self):
                self.reply()


        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(CERTIFICATE, KEY)
        server = ThreadingHTTPServer(("127.0.0.1", 443), Handler)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        server.serve_forever()
      ''
  );

  webCheck = withJobserver (
    pkgs.writers.writePython3 "crabby-streams-web-check"
      {
        flakeIgnore = [ "E501" ];
      }
      ''
        import json
        import re
        import subprocess
        import sys
        import time
        import urllib.error
        import urllib.request
        import uuid

        CHROMIUM, CHROMEDRIVER, SPKI = sys.argv[1:4]
        BASE = "http://127.0.0.1:8096"
        DRIVER = "http://127.0.0.1:9515"
        TITLE = "Synthetic Signal"
        WAIT = 120
        DRIVER_MARGIN = 30
        POLL = 0.5
        TICKS_PER_SECOND = 10_000_000
        INTRO_END = 20
        SKIP_POLL_MS = 50
        SKIP_LEAD = 4
        SKIP_SPEEDUP = 2
        SKIP_LANDING = 1
        MILLISECONDS = 1000
        CLIENT_VALUES = "${clientValues}"
        RESUMED_AFTER = 15
        DARK = 100
        BRIGHT = 180
        ELEMENT = "element-6066-11e4-a52e-4f735466cecf"
        ACTIVE = ".page:not(.hide) "
        EXTERNAL_CLIENT = 'MediaBrowser Client="VM Television", Device="Television", DeviceId="vm-tv-1", Version="1.0"'
        FETCH = "const done = arguments[arguments.length - 1]; fetch(arguments[0], {method: arguments[1], headers: {Authorization: arguments[2]}}).then(r => r.text().then(t => done({status: r.status, text: t}))).catch(e => done({status: 0, text: String(e)}));"
        VISIBLE = "const e = document.querySelector(arguments[0]); return !!e && e.offsetParent !== null && !e.classList.contains('hide');"
        VIDEO_TIME = "const v = document.querySelector('video'); return v && !v.paused && v.readyState > 2 ? v.currentTime : null;"
        BOTTOM_BRIGHTNESS = """
        const v = document.querySelector('video');
        if (!v || !v.videoWidth) { return null; }
        const c = document.createElement('canvas');
        c.width = v.videoWidth;
        c.height = v.videoHeight;
        const g = c.getContext('2d');
        g.drawImage(v, 0, 0);
        const top = Math.floor(c.height * 0.6);
        const d = g.getImageData(0, top, c.width, c.height - top).data;
        let brightest = 0;
        for (let i = 0; i < d.length; i += 4) { brightest = Math.max(brightest, d[i], d[i + 1], d[i + 2]); }
        return brightest;
        """
        FAILED_RESOURCES = "return performance.getEntriesByType('resource').filter(e => e.responseStatus >= 400).map(e => e.responseStatus + ' ' + e.name);"
        RECORD_PLAYBACK_INFO = """
        const original = window.fetch;
        window.recordedPlaybackInfo = [];
        window.fetch = function (resource, options) {
          const url = typeof resource === 'string' ? resource : resource.url;
          if (url.includes('/PlaybackInfo')) {
            window.recordedPlaybackInfo.push({url: url.replace(/api_key=[^&]*/i, 'api_key=X'), body: options && options.body});
          }
          return original.apply(this, arguments);
        };
        const open = XMLHttpRequest.prototype.open;
        const send = XMLHttpRequest.prototype.send;
        XMLHttpRequest.prototype.open = function (method, url) {
          this.recordedUrl = String(url);
          return open.apply(this, arguments);
        };
        XMLHttpRequest.prototype.send = function (body) {
          if (this.recordedUrl && this.recordedUrl.includes('/PlaybackInfo')) {
            window.recordedPlaybackInfo.push({url: this.recordedUrl.replace(/api_key=[^&]*/i, 'api_key=X'), body: body});
          }
          return send.apply(this, arguments);
        };
        """
        SKIP_WATCH = """
        window.skipWatch = {armed: false};
        setInterval(function () {
          const w = window.skipWatch;
          const v = document.querySelector('video');
          if (!w.armed || !v || w.clicked !== undefined) { return; }
          const b = document.querySelector('.skip-button');
          if (b && !b.classList.contains('hide') && !b.classList.contains('skip-button-hidden')) {
            w.before = v.currentTime;
            v.addEventListener('seeking', function () {
              if (w.jumped === undefined) {
                w.after = v.currentTime;
                w.jumped = performance.now();
              }
            });
            w.clicked = performance.now();
            b.click();
          }
        }, SKIP_POLL_MS);
        """.replace("SKIP_POLL_MS", str(SKIP_POLL_MS))
        API = """
        const done = arguments[arguments.length - 1];
        const c = JSON.parse(localStorage.getItem('jellyfin_credentials'));
        const s = c.Servers[0];
        const device = localStorage.getItem('_deviceId2');
        const header = 'MediaBrowser Client="Jellyfin Web", Device="Chrome", DeviceId="' + device + '", Version="12.4.0", Token="' + s.AccessToken + '"';
        fetch(arguments[0], {headers: {'Authorization': header}})
          .then(r => r.text().then(text => done({status: r.status, text: text})), e => done({status: 0, text: String(e)}));
        """


        def step(name):
            print("web check: " + name, flush=True)


        def call(method, path, body=None):
            data = None if body is None else json.dumps(body).encode()
            request = urllib.request.Request(DRIVER + path, data=data, method=method, headers={"Content-Type": "application/json"})
            try:
                with urllib.request.urlopen(request, timeout=WAIT + DRIVER_MARGIN) as response:
                    return json.load(response)["value"]
            except urllib.error.HTTPError as error:
                raise RuntimeError(method + " " + path + ": " + error.read().decode()) from None


        class Browser:
            def __init__(self):
                self.process = subprocess.Popen([CHROMEDRIVER, "--port=9515"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                self.session = None
                deadline = time.time() + WAIT
                while True:
                    try:
                        if call("GET", "/status")["ready"]:
                            break
                    except (OSError, RuntimeError):
                        if time.time() > deadline:
                            raise
                    time.sleep(POLL)
                arguments = ["--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--mute-audio", "--autoplay-policy=no-user-gesture-required", "--window-size=1280,800", "--user-data-dir=/tmp/web-check-profile", "--ignore-certificate-errors-spki-list=" + open(SPKI).read().strip()]
                options = {"binary": CHROMIUM, "args": arguments}
                capabilities = {"alwaysMatch": {"browserName": "chrome", "pageLoadStrategy": "eager", "timeouts": {"pageLoad": WAIT * MILLISECONDS}, "goog:chromeOptions": options, "goog:loggingPrefs": {"browser": "ALL"}}}
                self.session = "/session/" + call("POST", "/session", {"capabilities": capabilities})["sessionId"]
                call("POST", self.session + "/goog/cdp/execute", {"cmd": "Page.addScriptToEvaluateOnNewDocument", "params": {"source": RECORD_PLAYBACK_INFO + SKIP_WATCH}})

            def close(self):
                try:
                    if self.session:
                        call("DELETE", self.session)
                finally:
                    self.process.kill()
                    self.process.wait()

            def run(self, script, *arguments):
                return call("POST", self.session + "/execute/sync", {"script": script, "args": list(arguments)})

            def api(self, path):
                answer = call("POST", self.session + "/execute/async", {"script": API, "args": [path]})
                if answer["status"] != 200:
                    raise RuntimeError(path + ": " + str(answer["status"]) + " " + answer["text"][:500])
                return json.loads(answer["text"])

            def fetch(self, url, method, authorization):
                answer = call("POST", self.session + "/execute/async", {"script": FETCH, "args": [url, method, authorization]})
                if answer["status"] != 200:
                    raise RuntimeError(url + ": " + str(answer["status"]) + " " + answer["text"][:500])
                return json.loads(answer["text"])

            def go(self, url):
                try:
                    call("POST", self.session + "/url", {"url": url})
                except RuntimeError as error:
                    if '"error":"timeout"' not in str(error).replace(" ", ""):
                        raise
                    step("the page " + url + " did not load in " + str(WAIT) + " s")

            def text(self):
                return self.run("return document.body ? document.body.innerText : \"\";")

            def problems(self):
                failed = self.run(FAILED_RESOURCES)
                console = call("POST", self.session + "/se/log", {"type": "browser"})
                messages = [entry["level"] + " " + entry["message"] for entry in console if entry["level"] in ("WARNING", "SEVERE")]
                return "failed resources:\n" + "\n".join(failed) + "\nbrowser log:\n" + "\n".join(messages[-30:])

            def until(self, description, script, *arguments, timeout=WAIT):
                deadline = time.time() + timeout
                while time.time() < deadline:
                    value = self.run(script, *arguments)
                    if value:
                        return value
                    time.sleep(POLL)
                location = self.run("return location.href;")
                raise RuntimeError("timeout: " + description + " at " + location + "\n" + self.text()[:3000] + "\n" + self.problems())

            def element(self, css):
                self.until("visible " + css, VISIBLE, css)
                found = call("POST", self.session + "/element", {"using": "css selector", "value": css})
                if not isinstance(found, dict) or ELEMENT not in found:
                    raise RuntimeError("no element reference for " + css + ": " + json.dumps(found)[:500])
                return found[ELEMENT]

            def click(self, css):
                call("POST", self.session + "/element/" + self.element(css) + "/click", {})

            def type(self, css, text):
                call("POST", self.session + "/element/" + self.element(css) + "/value", {"text": text})

            def shows(self, text):
                return self.until("the text " + text, "return document.body && document.body.innerText.includes(arguments[0]);", text)

            def playing(self, after=0):
                return self.until("playback after " + str(after), VIDEO_TIME + "", timeout=WAIT) and self.until(
                    "playback after " + str(after),
                    "const t = (function() {" + VIDEO_TIME + "})(); return t !== null && t > arguments[0] ? t : null;",
                    after,
                )

            def first_time(self):
                return self.until("the start of playback", "const t = (function() {" + VIDEO_TIME + "})(); return t !== null && t > 0 ? t : null;")

            def resources(self):
                return self.run("const v = document.querySelector('video'); return performance.getEntriesByType('resource').map(e => e.name).concat(v && v.currentSrc ? [v.currentSrc] : []);")

            def stop(self):
                self.run("history.back();")
                self.until("the end of playback", "return !document.querySelector('video');")


        def main():
            browser = Browser()
            try:
                check(browser)
            finally:
                browser.close()


        def check(browser):
            step("log in through the identity provider")
            browser.go(BASE + "/web/")
            browser.until("the home page", "return location.hash.includes('home');")

            step("browse")
            browser.shows(TITLE)
            views = browser.api(BASE + "/UserViews")
            movies = next(view["Id"] for view in views["Items"] if view.get("CollectionType") == "movies")
            client = browser.run("const s = JSON.parse(localStorage.getItem('jellyfin_credentials')).Servers[0]; return [s.AccessToken, s.Id, localStorage.getItem('_deviceId2')];")
            user = uuid.UUID(browser.until("the user id", "return window.ApiClient && window.ApiClient.getCurrentUserId();"))
            with open(CLIENT_VALUES, "w") as target:
                json.dump(client + [user.hex, str(user)], target)
            browser.go(BASE + "/web/#/movies?topParentId=" + movies + "&collectionType=movies")
            browser.shows(TITLE)

            step("search")
            browser.go(BASE + "/web/#/search?query=Synthetic")
            browser.until("the search result", "const card = Array.from(document.querySelectorAll(arguments[0])).find(c => c.innerText.includes(arguments[1])); const link = card && card.querySelector('a, button'); if (link) { link.click(); } return !!link;", "#searchPage .card", TITLE)
            details = browser.until("the details page", "return location.hash.includes('details') && location.href;")
            item = re.search(r"id=([0-9a-f]+)", details).group(1)
            browser.until("the poster through the server", "return performance.getEntriesByType('resource').some(e => e.name.includes('/Items/' + arguments[0] + '/Images/Primary') && e.responseStatus === 200);", item)
            assert not any("image.tmdb.org" in name for name in browser.resources())

            step("play directly")
            browser.run("window.skipWatch.armed = true;")
            browser.click(ACTIVE + ".btnPlay")
            browser.playing(after=3)
            names = browser.resources()
            assert any("/Videos/" + item in name and "/stream" in name for name in names), [name for name in names if "/web/" not in name]
            dark = browser.run(BOTTOM_BRIGHTNESS)
            assert dark is not None and dark < DARK, dark

            step("skip the intro")
            skip = browser.until("a jump after the click on the skip button", "const w = window.skipWatch; return w.jumped !== undefined ? w : null;")
            natural = INTRO_END - 1 - skip["before"]
            waited = (skip["jumped"] - skip["clicked"]) / MILLISECONDS
            assert natural > SKIP_LEAD and waited * SKIP_SPEEDUP < natural, skip
            assert abs(skip["after"] - INTRO_END) < SKIP_LANDING, skip
            print("web check: skipped from " + str(skip["before"]) + " to " + str(skip["after"]) + " in " + str(waited) + " s", flush=True)
            browser.playing(after=INTRO_END + 3)
            browser.stop()

            step("resume")
            deadline = time.time() + WAIT
            while browser.api(BASE + "/UserItems/" + item + "/UserData").get("PlaybackPositionTicks", 0) < RESUMED_AFTER * TICKS_PER_SECOND:
                assert time.time() < deadline, "no saved position"
                time.sleep(POLL)
            resume = browser.api(BASE + "/UserItems/Resume")
            assert any(entry["Id"] == item for entry in resume["Items"]), resume
            detail = browser.api(BASE + "/Items/" + item)
            assert detail["UserData"]["PlaybackPositionTicks"] >= RESUMED_AFTER * TICKS_PER_SECOND, detail["UserData"]
            browser.go(details)
            browser.run("location.reload();")
            browser.click(ACTIVE + ".btnPlay")
            started = browser.first_time()
            assert started >= RESUMED_AFTER, started
            browser.stop()

            step("play transcoded with subtitles that the server renders")
            browser.run("localStorage.setItem('subtitleburnin', 'all'); performance.clearResourceTimings();")
            browser.go(details)
            browser.run("location.reload();")
            browser.click(ACTIVE + ".btnPlay")
            started = browser.first_time()
            browser.playing(after=started + 3)
            names = browser.resources()
            recorded = browser.run("return JSON.stringify(window.recordedPlaybackInfo || []);")
            assert any("master.m3u8" in name and "VideoCodec=copy" not in name for name in names), recorded
            bright = browser.until("burned-in subtitles", "const b = (function() {" + BOTTOM_BRIGHTNESS + "})(); return b !== null && b > arguments[0] ? b : null;", BRIGHT)
            print("web check: subtitle brightness " + str(bright), flush=True)
            browser.stop()

            step("mark as played")
            browser.go(details)
            browser.click(ACTIVE + ".btnPlaystate")
            deadline = time.time() + WAIT
            while not browser.api(BASE + "/UserItems/" + item + "/UserData").get("Played"):
                assert time.time() < deadline, "not played"
                time.sleep(POLL)

            step("authorize a Quick Connect code in Jellyfin Web")
            started = browser.fetch(BASE + "/QuickConnect/Initiate", "POST", EXTERNAL_CLIENT)
            browser.go(BASE + "/web/#/quickconnect?code=" + started["Code"])
            browser.click("#quickConnectPreferencesPage button[type=submit]")
            deadline = time.time() + WAIT
            while not browser.fetch(BASE + "/QuickConnect/Connect?secret=" + started["Secret"], "GET", EXTERNAL_CLIENT).get("Authenticated"):
                assert time.time() < deadline, "the code was not authorized"
                time.sleep(POLL)

            step("log out and stay logged out")
            browser.run("window.Dashboard.logout();")
            browser.until("the login page", "return location.hash.includes('login');")
            browser.go(BASE + "/web/")
            browser.element(ACTIVE + ".loginDisclaimer button")
            assert browser.run("return location.href;").startswith(BASE + "/web/"), browser.run("return location.href;")
            assert browser.run("return location.hash;").startswith("#/login"), browser.run("return location.hash;")
            assert browser.run("const f = document.querySelector(arguments[0]); return !!f && f.offsetParent === null;", ACTIVE + ".manualLoginForm")

            step("log in again from the login page")
            browser.click(ACTIVE + ".loginDisclaimer button")
            browser.until("the home page", "return location.hash.includes('home');")
            browser.shows(TITLE)

            step("done")


        main()
      ''
  );

  secretValues = builtins.attrValues secrets;
  checkSeconds = 900;
in
(pkgs.testers.runNixOSTest {
  name = "crabby-streams-web";

  nodes.machine = {
    imports = [ module ];

    nix.enable = false;

    virtualisation = {
      memorySize = 4096;
      cores = 4;
    };

    networking.hosts."127.0.0.1" = allHosts;

    fonts.packages = [ pkgs.dejavu_fonts ];

    systemd.tmpfiles.rules = [ "d ${secretDirectory} 0700 root root -" ] ++ secretRules;

    systemd.services.mock = {
      wantedBy = [ "multi-user.target" ];
      before = [ "crabby-streams.service" ];
      serviceConfig.ExecStart = "${mock} ${serverCertificate}/server.pem ${serverCertificate}/server.key ${package.settings.oidc.issuer} ${media}/movie.mkv ${cdnHost} ${credentialFile}";
    };

    services.crabby-streams = {
      enable = true;
      inherit package;
      credentials = secretFiles;
      fonts = [ pkgs.dejavu_fonts ];
    };
  };

  testScript = ''
    machine.wait_for_unit("mock.service")
    machine.wait_for_unit("crabby-streams.service")
    machine.wait_for_open_port(8096)

    import datetime

    status, _ = machine.execute(
        "timeout --kill-after=10 ${toString checkSeconds} ${webCheck} ${pkgs.chromium}/bin/chromium ${pkgs.chromedriver}/bin/chromedriver ${serverCertificate}/server.spki 2>&1"
        + " | tee /tmp/web-check.log | systemd-cat -t web-check; exit ''${PIPESTATUS[0]}",
        timeout=datetime.timedelta(seconds=${toString (checkSeconds + 60)}),
    )
    if status != 0:
        print(machine.succeed("cat /tmp/web-check.log"))
        print(machine.succeed("journalctl -u crabby-streams --no-pager | tail -n 80"))
    assert status == 0, "the Jellyfin Web checks failed"

    import json

    owners = {"tmdb": {"api.themoviedb.org"}, "torbox": {"api.torbox.app", "search-api.torbox.app"},
              "oidc": {"idm.example.org"}, "oidc-issued": {"idm.example.org"}}
    public = {"torrentio.strem.fun", "image.tmdb.org", "raw.githubusercontent.com",
              "api.theintrodb.org", "seadex.moe", "${cdnHost}"}
    metadata_persona = {"api.themoviedb.org"}
    server_persona = {"image.tmdb.org", "raw.githubusercontent.com", "idm.example.org", "api.theintrodb.org"}
    browser_persona = {"torrentio.strem.fun", "api.torbox.app", "seadex.moe", "${cdnHost}"}
    indexer_persona = {"search-api.torbox.app"}
    client_headers = ("cookie", "x-forwarded", "x-real-ip", "x-client-ip", "true-client-ip", "forwarded", "via",
                      "referer", "origin", "x-emby", "x-mediabrowser")
    client_value_count = 7
    client = json.loads(machine.succeed("cat ${clientValues}")) + ["${subject}", "${userName}"]
    assert len(client) == client_value_count and all(client), client
    records = [
        json.loads(line[len("mock: "):])
        for line in machine.succeed("journalctl -u mock --no-pager -o cat").splitlines()
        if line.startswith("mock: ")
    ]
    hosts = {record["request"]["host"] for record in records}
    for expected in ["idm.example.org", "api.themoviedb.org", "api.torbox.app", "torrentio.strem.fun",
                     "image.tmdb.org", "raw.githubusercontent.com", "seadex.moe", "${cdnHost}"]:
        assert expected in hosts, (expected, hosts)
    assert any(record["request"]["host"] == "image.tmdb.org" and record["request"]["path"].endswith("/vmposter.png")
               for record in records), "the server did not get the poster"
    for record in records:
        request = record["request"]
        host = request["host"]
        assert host in metadata_persona | server_persona | browser_persona | indexer_persona, request
        assert not request["oversized"], request
        names = [name.lower() for name, _ in request["headers"]]
        headers = {name.lower(): value for name, value in request["headers"]}
        for name in record["credentials"]:
            assert host in owners.get(name, set()), (name, request)
        text = json.dumps(request).lower()
        for value in client:
            assert value.lower() not in text, (value, request)
        assert not any(name.startswith(client_headers) for name in names), request
        if host in public:
            assert "authorization" not in headers and not record["credentials"], request
        if host == "idm.example.org" and request["path"] == "/ui/oauth2":
            continue
        assert names.count("user-agent") <= 1, request
        agent = headers.get("user-agent")
        if host in metadata_persona:
            assert agent is None, request
        elif host in server_persona:
            assert agent and agent.startswith("Jellyfin-Server/") and "sec-ch-ua" not in headers, request
        elif host in browser_persona:
            assert agent and agent.startswith("Mozilla/5.0 ") and "Chrome/" in agent, request
            assert "HeadlessChrome" not in agent and "sec-ch-ua" in headers, request
        else:
            assert agent and agent.startswith("Prowlarr/") and "sec-ch-ua" not in headers, request

    journal = machine.succeed("journalctl -b --no-pager")
    for secret in ${builtins.toJSON secretValues}:
        assert secret not in journal, "the journal has a secret"
  '';
}).overrideTestDerivation
  (previous: {
    nativeBuildInputs = (previous.nativeBuildInputs or [ ]) ++ [ jobserver ];
  })
