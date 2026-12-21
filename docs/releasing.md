# Releasing Basewright

## Every release

1. Set the same version in `Cargo.toml` (`[workspace.package]`) and `npm/package.json`.
   Add this version to `release-notes.json` (move the `next` changes into a new
   first entry with today's date and a one-sentence summary), then run
   `node scripts/release-notes.mjs`. That one file is the source of the
   website's release notes (`/releases`), the version on its home page, and the
   GitHub release text. CI fails if the version has no entry or the page is out
   of date. In Claude Code, the `release-notes` skill drafts the entry from the
   merged PRs.
2. Merge to `main`. Every CI run also checks the upgrade path:
   `scripts/upgrade-test.py` builds a workspace with the previous release's
   program, then opens it with this build (SQLite and PostgreSQL) and checks
   nothing was lost and the rules still hold.
3. Push a tag `v<version>`, for example `v0.0.2`.

The `build` workflow then:

- builds the program for Linux, Windows and macOS and attaches the files, with
  checksums, to a GitHub Release;
- attaches `basewright-worker.tar.gz` and `basewright-worker.zip`: the Cloudflare
  Worker, already built, so it can be deployed without Rust;
- pushes the container image to `ghcr.io/ossmalaysia/basewright`;
- publishes `@ossmalaysia/basewright` to npm.

The workflow refuses to run a release if the tag, Cargo and npm versions differ.

## npm publishing

npm publishing uses npm trusted publishing: no token is stored in GitHub. On
npmjs.com, the package `@ossmalaysia/basewright` → **Settings** → **Trusted
publishing** names the GitHub repository `ossmalaysia/basewright` and the workflow
`build.yml`. The `npm` job asks GitHub for a short-lived OIDC token
(`id-token: write`) and npm exchanges it for a one-time publish credential.

If the repository or workflow file is renamed, update the trusted publisher on
npmjs.com first, or the npm step of the next release fails. The GitHub Release
and the container image do not depend on it.
