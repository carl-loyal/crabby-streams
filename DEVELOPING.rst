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

Dependency versions
===================

``Cargo.lock`` has one version of each crate. ``cargo update`` and
``cargo generate-lockfile`` can add a second version of a crate. After you
change the lock file, find these crates and select one version with
``cargo update --precise``:

.. code-block:: console

   nix develop -c cargo tree --duplicates
   nix develop -c cargo update --package CRATE@VERSION --precise OTHER

``nix flake check`` stops if a crate has two versions.

Two exceptions are in the ``skip`` list of ``deny.toml``. First, ``Cargo.lock``
has ``syn`` 2 and ``syn`` 3. ``rusqlite`` uses ``sqlite-wasm-rs`` for the
WebAssembly target only. Through ``rsqlite-vfs`` and ``thiserror``, that crate
needs ``syn`` 3. The other crates need ``syn`` 2. The build for Linux does not
compile ``syn`` 3. ``cargo-deny`` checks only the Linux target, thus it does
not find ``syn`` 3 and shows a warning for the ``skip`` entry.

Second, ``Cargo.lock`` has ``bindgen`` 0.72 and ``bindgen`` 0.73. The TLS
crate ``btls-sys`` of ``wreq`` needs 0.72. ``ffmpeg-sys-next`` 9 needs 0.73.
Version 8 of ``ffmpeg-next`` uses 0.72, but it has no safe interface for
custom input and output. For the same reason, ``Cargo.lock`` has ``shlex`` 1
for ``bindgen`` 0.72 and ``shlex`` 2 for ``bindgen`` 0.73. All these versions
run only in build scripts. They are not in the executable.

Build settings
==============

The build script of ``crabby-config`` reads the file in ``CRABBY_SETTINGS``.
If the variable is not set, it reads ``settings.toml``. To try other
settings, give a different file:

.. code-block:: console

   nix develop -c env CRABBY_SETTINGS=/path/to/settings.toml cargo build

Golden data
===========

The tests of ``crabby-trash`` compare the results with Radarr, Sonarr and
Recyclarr. The data is in ``crates/trash/tests/data/golden``. After you
change the TRaSH Guides revision in ``nix/trash.nix``, make the data again:

.. code-block:: console

   nix run .#golden

The command runs the services in the Nix sandbox without network access.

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
