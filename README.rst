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
32 characters or more. Make a random key one time and keep it. If you change
the key, the users must log in again:

.. code-block:: console

   openssl rand -base64 48 > storage-key

Start
=====

.. code-block:: console

   crabby-streams

Options:

``--help``
   Show the help text.

``--version``
   Show the version.
