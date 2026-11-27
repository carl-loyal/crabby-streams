# Rules for this repository

These rules apply to all work in this repository. They also apply to this file.

## This file

- Do not change this file without the approval of a person.
- To propose a change, write the full new text to `AGENTS.md.proposed`. Then
  show the difference and ask for approval.
- Change this file only after a person approves the change.

## Development notes

- `DEVELOPING.rst` gives only the general development commands.
- Do not put requirements, plans, design notes or decisions in the repository.

## Language and characters

- Use only ASCII characters. This applies to all files, all file names and all
  commit messages.
- Input data and generated binary files do not have to use ASCII characters.
- Test data from an upstream project can use UTF-8 characters.
- Write `README.rst` and `DEVELOPING.rst` in ASD-STE100 Simplified Technical
  English.
- Use the reStructuredText format for `README.rst` and `DEVELOPING.rst`.
- Write the help text of the executable in ASD-STE100 Simplified Technical
  English.
- Write this file in ASD-STE100 Simplified Technical English.

## Comments

- Remove all comments from all files. The header that Cargo writes at the top
  of `Cargo.lock` is an exception.
- A functional comment, for example a shebang line or a `shellcheck` directive,
  is an exception.
- The code must be clear without comments.
- Give a name to each value that is not clear.

## Rust code

- Do not use unsafe Rust code. Each crate in the workspace forbids it.
- The crate `crabby-media` is the only exception, because FFmpeg has no safe
  interface for custom input and output. Keep its unsafe code in one module and
  keep that module small.
- Add a dependency only if the standard library and the current dependencies
  cannot do the work. A protocol or a cryptographic function that is difficult
  to make correct is a good reason for a dependency.
- `Cargo.lock` must have only one version of each crate. If this is not
  possible, add the crate to the `skip` list in `deny.toml`. Then write the
  reason in `DEVELOPING.rst`.
- Only the crate `crabby-egress` sends outbound HTTP requests. Only that crate
  uses `wreq`.
- Do not allocate memory for each packet, each chunk or each frame if a value
  with a fixed size can do the work.
- Send media bytes as shared `Bytes` values. Do not copy them.

## Secrets and test content

- Do not read a credential file or an API key into the session. Do not show,
  log or copy a secret.
- To use a secret in a test, give the path of the credentials directory to the
  program in `CREDENTIALS_DIRECTORY`.
- A test that uses an API key or real media content must not be in a commit.
  Put these tests in the directory `local`.
- Use only test content that has a license that permits this use. The Blender
  open movies under CC BY are an example.
- Make the media for the tests in the repository from synthetic sources, for
  example the FFmpeg `lavfi` sources.

## Files in a commit

Put only these files in a commit:

- `flake.nix`
- `flake.lock`
- `.gitignore`
- The Rust code, with each `Cargo.toml`, `Cargo.lock` and `.cargo/config.toml`
- `settings.toml` and `deny.toml`
- The Nix files and the shell files in `nix`
- The files of the web helper
- The data files for the tests
- `README.rst`
- `DEVELOPING.rst`
- `LICENSE`
- `AGENTS.md`
- The GitHub Actions configuration in `.github`

Add all other files to `.git/info/exclude`.

`.gitignore` must have only the Nix result directory and the Cargo target
directory.

## Commit messages

- Use the Conventional Commits specification.
- Use only the type and the description: `type: description`.
- Do not use a scope, a body, a footer or an exclamation mark.
- Do not add a `Co-Authored-By` line.
- Use the name and the email address from the Git configuration.
- Keep the author date and the commit date of each commit.

## Quality

- Format all files before you put them in a commit.
- Use the lint tools on all files before you put them in a commit.
- Use Nix to build, check and test. The Cargo commands in the Nix shell are
  only for fast work between two commits.
- At each commit, the `nix build` and `nix flake check` commands must not give
  an error. `nix flake check` builds the package and runs the tests, Clippy,
  rustfmt and `cargo-deny`.

## Documentation

- `README.rst` must have only the data that is necessary for a user.
- `README.rst` must not have a legal section.
- `README.rst` must not have a safety warning. The `LICENSE` file gives this
  data.
- The help text of the executable must not have a safety warning.
- The help text and `README.rst` must use the same words for the same thing.

## License

The license is AGPL-3.0-only. The `LICENSE` file has the text of the GNU Affero
General Public License, version 3. Code that is ported from Radarr or Sonarr
keeps the GPL-3.0 license of its source.

## Build jobs

The Nix builds of this project use the shared jobserver `/dev/steve` through
`nix/jobserver`. If `/dev/steve` is not available, the builds use
`NIX_BUILD_CORES` jobs.

- Add `nix/jobserver` to the `nativeBuildInputs` of each derivation of this
  project.
- Do not pass `-j` to Nix, Make, Ninja or Cargo.
- Do not set `MAKEFLAGS`, `NIX_BUILD_CORES` or `enableParallelBuilding`.
- The Nix shell sets `CARGO_MAKEFLAGS` if `/dev/steve` is available.

## Commands

The Nix shell gives the Rust tools:

```console
nix develop -c cargo build
nix develop -c cargo test
nix develop -c cargo fmt
nix develop -c cargo clippy --all-targets -- -D warnings
```

Nix makes the package:

```console
nix build
```

Nix does the tests and finds errors:

```console
nix flake check
```

The other tools are not in the Nix shell. Get each one from nixpkgs:

```console
nix shell nixpkgs#nixfmt -c nixfmt --check flake.nix nix
nix shell nixpkgs#statix -c statix check
nix shell nixpkgs#deadnix -c deadnix --fail flake.nix nix
nix shell nixpkgs#shellcheck -c shellcheck nix/jobserver/hook.sh
nix shell nixpkgs#taplo -c taplo fmt --check
nix shell --impure --expr '
  let pkgs = (builtins.getFlake "nixpkgs").legacyPackages.x86_64-linux;
  in pkgs.python3.withPackages (p: [ p.docutils p.pygments ])
' -c sh -c 'for f in README.rst DEVELOPING.rst; do
  rst2pseudoxml --exit-status=1 "$f" >/dev/null || exit 1; done'
```

If the directory of the web helper exists, also use this command:

```console
nix shell nixpkgs#prettier -c prettier --check crates/server/helper
```

If the directory `.github` exists, also use these commands:

```console
nix shell nixpkgs#prettier -c prettier --check .github
nix shell nixpkgs#actionlint -c actionlint
```

Use these two commands on this file:

```console
nix shell nixpkgs#mdformat -c mdformat --check --wrap 79 AGENTS.md
nix shell nixpkgs#markdownlint-cli -c markdownlint AGENTS.md
```

There is no formatter for the RST files. The commands above only find errors in
the format. Keep the text lines of the RST files at 79 characters or less. A
line in a table can be longer.

`.cargo/config.toml` controls the dependency versions. Cargo waits two days
before it accepts a new dependency version.
