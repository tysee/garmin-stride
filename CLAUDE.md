# Claude Code

[AGENTS.md](AGENTS.md), imported below, holds the project's conventions and boundaries;
read it before any change.

@AGENTS.md

## Releases

- Releases are made only by release-please. Never create, move or delete tags or GitHub
  releases, and never change the version in `Cargo.toml` or `Cargo.lock`,
  `.release-please-manifest.json` or `CHANGELOG.md` by hand.
- Pull request titles are Conventional Commit headers: `feat:`, `fix:`, `chore:`,
  `feat!:` and the other types listed in AGENTS.md. Pull requests are squash merged, so
  the title is the commit release-please reads.
- Only the maintainer merges pull requests, the release pull request included. Never
  merge, tag, release or deploy.
