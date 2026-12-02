==============
crabby-streams
==============

crabby-streams is a media server with a Jellyfin API. It finds movies and
series on TMDB. When you start playback, it selects the best release with the
rules of the TRaSH Guides, gets the release through TorBox and sends the
stream to the client. Use the embedded Jellyfin Web as the client.

Build
=====

Build the package with Nix:

.. code-block:: console

   nix build

The build settings set all values that are not secrets. ``settings.toml``
has the default settings. To change a setting, build the package with
``withSettings``:

.. code-block:: nix

   crabby-streams.packages.x86_64-linux.default.withSettings {
     listen = "[::]:8096";
     public-url = "https://media.example.org";
   }

An incorrect setting stops the build.

Each indexer in ``sources.newznab`` and ``sources.torznab`` can have limits.
The server obeys these limits for all requests to the indexer:

- ``concurrent-requests``: the maximum number of requests at the same time.
  Other requests wait.
- ``requests-per-day``: the maximum number of requests in 24 hours. A
  download of an NZB file is also a request.
- ``grabs-per-day``: the maximum number of NZB file downloads in 24 hours.

If an indexer has no value for a limit, the server does not use that limit.
When the server starts, the count for 24 hours starts at zero.

Each indexer can also have these values:

- ``spoof``: if true, the server sends the requests as Prowlarr does. If
  false (the default), the user agent is ``crabby-streams/`` and the version.
- ``happy-eyeballs``: if true (the default), the server tries the next
  address of the indexer after 300 ms, also with the other IP version. If
  false, it tries the next address only after an error. Set it to false if
  the indexer limits the number of addresses:

.. code-block:: nix

   crabby-streams.packages.x86_64-linux.default.withSettings {
     sources.newznab = [
       {
         name = "example";
         url = "https://indexer.example.org/api";
         api-key = true;
         spoof = false;
         happy-eyeballs = false;
         concurrent-requests = 1;
         requests-per-day = 100;
         grabs-per-day = 25;
       }
     ];
   }

The server sorts the releases with the rules of the TRaSH Guides. A release
with a better quality is always first. For releases with the same quality,
the server adds a value to the custom format score of each release that it
can play immediately:

- ``trash.cached-score``: TorBox has the release in its cache, or the TorBox
  account has the release ready.
- ``trash.direct-score``: the server streams the release from Usenet
  directly. This is possible only if ``usenet.direct-streaming`` is true and
  the credentials for the NNTP account are given.

Each value must be from 0 to 100000. A value of 0 does not change the order.

When a user starts to play an item, the server plays first a release that
it can play immediately, if this release has a custom format score of 0 or
more. If the first release in the order is not available immediately, the
server adds it to the TorBox account. TorBox can then have it in its cache
the next time. When the server only shows an item, or when it prepares the
next episode, it uses the order above.

If the server streams a Usenet release directly and articles of the release
are missing, the server adds the release to the TorBox account if the news
server has the PAR2 recovery files of the release. TorBox then repairs the
release, and the server tries the next release.

If the identity provider or a source uses a private certificate authority,
give the PEM files of the authority in ``tls.extra-roots``. A file can have
more than one certificate. The build reads the files. The build reads a
relative path from the directory of the settings file. Use absolute
paths. The server then also accepts the certificates of this authority.

Secrets
=======

The server reads the secrets from the systemd credentials directory. Give
each secret as a file with one of these names:

- ``torbox-api-key``
- ``torbox-nntp-username`` and ``torbox-nntp-password``
- ``tmdb-read-token``
- ``oidc-client-secret``
- ``storage-key``
- ``indexer-<name>`` for each indexer that needs an API key

The ``storage-key`` encrypts the refresh tokens in the database. It must have
32 bytes or more. Make a random key one time and keep it. If you change
the key, the users must log in again:

.. code-block:: console

   openssl rand -base64 48 > storage-key

NixOS module
============

The flake has the module ``nixosModules.default``. The module makes the
service ``crabby-streams`` with its own user and the systemd hardening:

.. code-block:: nix

   services.crabby-streams = {
     enable = true;
     package = crabby-streams.packages.x86_64-linux.default.withSettings {
       public-url = "https://media.example.org";
     };
     credentials = {
       torbox-api-key = "/run/secrets/torbox-api-key";
       tmdb-read-token = "/run/secrets/tmdb-read-token";
       oidc-client-secret = "/run/secrets/oidc-client-secret";
       storage-key = "/run/secrets/storage-key";
     };
   };

Each credential is the path of a secret file outside the Nix store. The
module stops the build if a necessary secret is missing or if a name is not
known.

The encoder ``qsv`` needs the Intel media driver. Add the driver to the
graphics settings of the host:

.. code-block:: nix

   hardware.graphics = {
     enable = true;
     extraPackages = [ pkgs.intel-media-driver pkgs.vpl-gpu-rt ];
   };

``services.crabby-streams.fonts`` gives the fallback fonts for the subtitles
that the server renders.

State
=====

The server keeps the database in the systemd state directory. Systemd gives
this directory in the ``STATE_DIRECTORY`` variable.

Identity provider
=================

The server uses an OpenID Connect identity provider. The provider must
support discovery, the authorization code flow with PKCE (S256) and refresh
tokens. It must sign the ID tokens with ES256.

Make a confidential client in the identity provider:

- Client ID: ``oidc.client-id`` of the build settings.
- Redirect URL: ``<public-url>/link/callback``.
- Scopes: ``oidc.scopes``. If the provider gives a refresh token only for
  ``offline_access``, add this scope.
- Client authentication: the client secret with HTTP Basic.

Set ``oidc.issuer`` to the issuer URL of the provider. Put the client secret
in the ``oidc-client-secret`` file. Give access to the client only to the
users of the server. The user name is the ``preferred_username`` claim.

The claims of the user set the language, the quality, the categories and the
anime audio. ``oidc.claims`` gives the names of the claims. A claim is a
string or a list of strings, for example ``"media_language": "de"`` and
``"media_categories": ["anime"]``.

Libraries
=========

The server has three libraries: Movies, Shows and Anime. It fills each
library from the TMDB lists of the build settings and refreshes the lists at
an interval. A user sees the Anime library only if the categories claim of
the user has ``anime``.

A title is anime if it has the TMDB genre Animation and one of these is
true:

- The original language is Japanese.
- The title has the TMDB keyword anime.

Log in
======

Open ``<public-url>/web`` in a browser. The server sends you to the identity
provider. After you log in, Jellyfin Web opens. After you log out, Jellyfin
Web shows its login page. To log in again, select Log in.

Other Jellyfin clients log in only with Quick Connect. The Jellyfin Android
app is one of these clients.

1. In the client, select Quick Connect. The client shows a code.
2. Open ``<public-url>/web`` in a browser and log in.
3. In the user menu, select Quick Connect.
4. Type the code and select Authorize.

To see and revoke the devices that can log in, open ``<public-url>/link`` in a
browser. If the identity provider revokes a user, the server revokes all
devices of the user.

Start
=====

.. code-block:: console

   crabby-streams

Options:

``--help``
   Show the help text.

``--version``
   Show the version.
