# Claude Code instructions

Read [AGENTS.md](AGENTS.md) first. It is the project guide for every agent and
contributor, and this file adds nothing that contradicts it.

## Releases

- A release is a promotion: a pull request from `main` into `release`, merged with
  a merge commit. Its merge runs `.github/workflows/release.yml`.
- Never commit or push to `release`. A fix goes into `main` and ships with the
  next promotion.
- The version is a normal pull request into `main` that changes `version` in
  `Cargo.toml` and the `garmin-stride` entry of `Cargo.lock`.
- Never create, move or delete a tag by hand. The Release run alone creates
  `v<version>` and the GitHub release.
