======================
Develop crabby-streams
======================

Build and test
==============

Nix builds the package, runs the tests and finds errors:

.. code-block:: console

   nix build
   nix flake check

``nix flake check`` runs the tests, Clippy, rustfmt, ``cargo-deny``, Taplo
and the lint tools.

For fast work between two commits, use Cargo in the Nix shell:

.. code-block:: console

   nix develop -c cargo build
   nix develop -c cargo test
   nix develop -c cargo clippy --all-targets -- -D warnings
   nix develop -c cargo fmt

Build settings
==============

The build script of ``crabby-config`` reads the file in ``CRABBY_SETTINGS``.
If the variable is not set, it reads ``settings.toml``. To try other
settings, give a different file:

.. code-block:: console

   nix develop -c env CRABBY_SETTINGS=/path/to/settings.toml cargo build

Secrets for local tests
=======================

The server reads its secrets from the directory in
``CREDENTIALS_DIRECTORY``. Give this directory to the program. Do not show
the files.

.. code-block:: console

   nix develop -c env CREDENTIALS_DIRECTORY=/path/to/credentials cargo run

Put tests that use secrets or real media in the directory ``local``. Do not
put them in a commit.

Jobserver
=========

The Nix builds and the Nix shell use the shared jobserver ``/dev/steve``
through the hook in ``nix/jobserver``. If the device is not available, the
builds use ``NIX_BUILD_CORES`` jobs. Do not pass ``-j``.
