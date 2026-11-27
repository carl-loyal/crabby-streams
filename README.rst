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

   crabby-streams.withSettings {
     listen = "[::]:8096";
     public-url = "https://media.example.org";
   }

An incorrect setting stops the build.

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

State
=====

The server keeps the database in the systemd state directory. Systemd gives
this directory in the ``STATE_DIRECTORY`` variable.

Identity provider
=================

Make an OAuth2 client in Kanidm with the client ID of the build settings. Set
this redirect URL:

.. code-block:: text

   <public-url>/link/callback

The claims of the user set the language, the quality, the categories and the
anime audio. The build settings give the names of the claims.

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

Jellyfin clients log in only with Quick Connect:

1. In the client, select Quick Connect. The client shows a code.
2. Open ``<public-url>/link`` in a browser and log in with Kanidm.
3. Type the code and select Authorize.

On the same page, you can see and revoke the devices that can log in. If
Kanidm revokes a user, the server revokes all devices of the user.

Start
=====

.. code-block:: console

   crabby-streams

Options:

``--help``
   Show the help text.

``--version``
   Show the version.
